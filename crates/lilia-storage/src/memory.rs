//! Memories and their versions. This module stores what it is given; the rules are in
//! `lilia-product`. What was damaged in an older home is read as far as it can be, so that no
//! memory hides the others and none is out of the user's reach.

use lilia_contracts::{
    ConversationId, MemoryAuthor, MemoryContent, MemoryFeedback, MemoryId, MemoryScope,
    MemoryState, MemoryVersion, ProductError, ProductMemory, ProductResult, ProductRevision,
    ProjectId,
};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Params, Row, params};
use serde::de::DeserializeOwned;

use crate::product::{db_err, encode_json, invalid_id};
use crate::product_tx::map_revision;
use crate::{ProductTx, SqliteProductStore, ensure_expected_revision};

const COLUMNS: &str = "id, scope, project_id, conversation_id, title, content, tags_json, version,
     source, state, always, feedback, merged_into, kept_apart_json, provided_count,
     last_provided_at, counted_since, kept_at, created_at_ms, updated_at_ms, revision";
const VERSION_COLUMNS: &str = "number, title, content, tags_json, author, conversation_id,
     created_at, restored_from, merged_json";

impl SqliteProductStore {
    pub fn get_memory(&self, id: &MemoryId) -> ProductResult<ProductMemory> {
        self.with_conn(|conn| memory_on(conn, id))?
            .ok_or_else(|| not_found(id))
    }

    /// Of every scope and state, the last changed first.
    pub fn list_memories(&self) -> ProductResult<Vec<ProductMemory>> {
        self.with_conn(|conn| read_memories(conn, "", []))
    }

    /// The active memories that contain one of `words`, with a rank that is lower the better one
    /// fits. At most `limit`, the best first.
    pub fn search_memories(
        &self,
        words: &[&str],
        limit: usize,
    ) -> ProductResult<Vec<(MemoryId, f64)>> {
        let expression = words
            .iter()
            .map(|word| format!("\"{}\"", word.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ");
        if expression.is_empty() {
            return Ok(Vec::new());
        }
        self.with_conn(|conn| {
            conn.prepare(
                "SELECT id, bm25(product_memory_index, 0.0, 2.0, 1.0, 1.5) AS rank
                 FROM product_memory_index WHERE product_memory_index MATCH ?1
                 ORDER BY rank LIMIT ?2",
            )
            .and_then(|mut statement| {
                statement
                    .query_map(params![expression, limit as i64], |row| {
                        Ok((memory_id(row, 0)?, row.get(1)?))
                    })?
                    .collect()
            })
            .map_err(db_err)
        })
    }

    /// Leaves the revisions as they are.
    pub fn count_provided_memories(&self, ids: &[MemoryId], at: i64) -> ProductResult<()> {
        let ids = encode_json(&ids)?;
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE product_memories SET
                   provided_count = provided_count + 1, last_provided_at = ?2
                 WHERE id IN (SELECT value FROM json_each(?1))",
                params![ids, at],
            )
            .map_err(db_err)
        })?;
        Ok(())
    }

    /// See [`ProductTx::memory_version`].
    pub fn get_memory_version(
        &self,
        id: &MemoryId,
        number: u32,
    ) -> ProductResult<Option<MemoryVersion>> {
        self.with_conn(|conn| version_on(conn, id, number))
    }

    /// At most `limit` versions below `before`, the newest first, and whether there are more below
    /// them.
    pub fn list_memory_versions(
        &self,
        id: &MemoryId,
        before: Option<u32>,
        limit: u32,
    ) -> ProductResult<(Vec<MemoryVersion>, bool)> {
        self.with_conn(|conn| {
            conn.prepare(&format!(
                "SELECT {VERSION_COLUMNS} FROM product_memory_versions
                 WHERE memory_id = ?1 AND number < ?2 ORDER BY number DESC LIMIT ?3"
            ))
            .and_then(|mut statement| {
                let before = before.map_or(i64::MAX, i64::from);
                statement
                    .query_map(
                        params![id.as_str(), before, i64::from(limit) + 1],
                        map_version,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map(|mut versions| {
                let has_older = versions.len() > limit as usize;
                versions.truncate(limit as usize);
                (versions, has_older)
            })
            .map_err(db_err)
        })
    }
}

impl ProductTx<'_> {
    pub fn memory(&self, id: &MemoryId) -> ProductResult<Option<ProductMemory>> {
        memory_on(self.conn, id)
    }

    /// In every state, the last changed first.
    pub fn memories_of(
        &self,
        scope: MemoryScope,
        project: Option<&ProjectId>,
        conversation: Option<&ConversationId>,
    ) -> ProductResult<Vec<ProductMemory>> {
        read_memories(
            self.conn,
            "WHERE scope = ?1 AND project_id IS ?2 AND conversation_id IS ?3",
            params![
                scope.as_str(),
                project.map(ProjectId::as_str),
                conversation.map(ConversationId::as_str)
            ],
        )
    }

    pub fn memory_version(
        &self,
        id: &MemoryId,
        number: u32,
    ) -> ProductResult<Option<MemoryVersion>> {
        version_on(self.conn, id, number)
    }

    /// Stores a new memory with its first version, unless there is one with its id. Returns whether
    /// it did.
    pub fn insert_memory(
        &self,
        memory: &ProductMemory,
        version: &MemoryVersion,
    ) -> ProductResult<bool> {
        let inserted = self
            .conn
            .execute(
                &format!(
                    "INSERT INTO product_memories({COLUMNS}) VALUES (
                       ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                       ?18, ?19, ?20, ?21
                     ) ON CONFLICT(id) DO NOTHING"
                ),
                params![
                    memory.id.as_str(),
                    memory.scope.as_str(),
                    memory.project_id.as_ref().map(ProjectId::as_str),
                    memory.conversation_id.as_ref().map(ConversationId::as_str),
                    memory.content.title,
                    memory.content.text,
                    encode_json(&memory.content.tags)?,
                    memory.version,
                    memory.origin.as_str(),
                    memory.state.as_str(),
                    memory.always,
                    memory.feedback.as_str(),
                    memory.merged_into.as_ref().map(MemoryId::as_str),
                    encode_json(&memory.kept_apart)?,
                    memory.provided_count as i64,
                    memory.last_provided_at,
                    memory.counted_since,
                    memory.kept_at,
                    memory.created_at,
                    memory.updated_at,
                    memory.revision.get() as i64,
                ],
            )
            .map_err(db_err)?
            > 0;
        if inserted {
            self.insert_memory_version(&memory.id, version)?;
        }
        Ok(inserted)
    }

    /// Stores `memory` if the stored one still has the revision `expected`, and gives it the next
    /// one. Its content only changes to that of `version`, which is added to the others. How often
    /// it was provided stays as it is stored.
    pub fn update_memory(
        &self,
        mut memory: ProductMemory,
        expected: ProductRevision,
        version: Option<&MemoryVersion>,
    ) -> ProductResult<ProductMemory> {
        let stored = self
            .memory(&memory.id)?
            .ok_or_else(|| not_found(&memory.id))?;
        ensure_expected_revision(expected.into(), stored.revision)?;
        memory.revision = expected.next();
        match version {
            None => memory.content = stored.content,
            Some(version) => {
                memory.version = version.number;
                memory.content = version.content.clone();
                memory.updated_at = version.created_at;
                self.insert_memory_version(&memory.id, version)?;
                self.conn
                    .execute(
                        "UPDATE product_memories SET title = ?2, content = ?3, tags_json = ?4
                         WHERE id = ?1",
                        params![
                            memory.id.as_str(),
                            memory.content.title,
                            memory.content.text,
                            encode_json(&memory.content.tags)?,
                        ],
                    )
                    .map_err(db_err)?;
            }
        }
        self.conn
            .execute(
                "UPDATE product_memories SET
                   scope = ?2, project_id = ?3, conversation_id = ?4, version = ?5, state = ?6,
                   always = ?7, feedback = ?8, merged_into = ?9, kept_apart_json = ?10,
                   kept_at = ?11, updated_at_ms = ?12, revision = ?13
                 WHERE id = ?1",
                params![
                    memory.id.as_str(),
                    memory.scope.as_str(),
                    memory.project_id.as_ref().map(ProjectId::as_str),
                    memory.conversation_id.as_ref().map(ConversationId::as_str),
                    memory.version,
                    memory.state.as_str(),
                    memory.always,
                    memory.feedback.as_str(),
                    memory.merged_into.as_ref().map(MemoryId::as_str),
                    encode_json(&memory.kept_apart)?,
                    memory.kept_at,
                    memory.updated_at,
                    memory.revision.get() as i64,
                ],
            )
            .map_err(db_err)?;
        Ok(memory)
    }

    /// Deletes a memory with all its versions. What was merged into it stays, loses the reference
    /// and has its revision raised. Returns those memories.
    pub fn delete_memory(&self, id: &MemoryId) -> ProductResult<Vec<(String, ProductRevision)>> {
        self.conn
            .execute(
                "DELETE FROM product_memories WHERE id = ?1",
                params![id.as_str()],
            )
            .map_err(db_err)?;
        self.raise_revisions(
            "UPDATE product_memories SET merged_into = NULL, revision = revision + 1
             WHERE merged_into = ?1 RETURNING id, revision",
            id.as_str(),
        )
    }

    /// Those of one conversation go with it. The others were meant for the conversations of `from`
    /// and are switched off.
    pub(crate) fn move_memories(&self, from: &ProjectId, to: &ProjectId) -> ProductResult<()> {
        self.conn
            .execute(
                "UPDATE product_memories SET
                   project_id = ?2, revision = revision + 1,
                   state = CASE WHEN scope = 'project' AND state = 'active'
                     THEN 'disabled' ELSE state END
                 WHERE project_id = ?1",
                params![from.as_str(), to.as_str()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    fn insert_memory_version(&self, id: &MemoryId, version: &MemoryVersion) -> ProductResult<()> {
        self.conn
            .execute(
                &format!(
                    "INSERT INTO product_memory_versions(memory_id, {VERSION_COLUMNS})
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"
                ),
                params![
                    id.as_str(),
                    version.number,
                    version.content.title,
                    version.content.text,
                    encode_json(&version.content.tags)?,
                    version.author.as_str(),
                    version.conversation_id.as_ref().map(ConversationId::as_str),
                    version.created_at,
                    version.restored_from,
                    encode_json(&version.merged)?,
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }
}

fn not_found(id: &MemoryId) -> ProductError {
    ProductError::NotFound {
        entity: "memory".into(),
        id: id.as_str().into(),
    }
}

fn memory_on(conn: &Connection, id: &MemoryId) -> ProductResult<Option<ProductMemory>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM product_memories WHERE id = ?1"),
        params![id.as_str()],
        map_memory,
    )
    .optional()
    .map_err(db_err)
}

fn read_memories(
    conn: &Connection,
    selection: &str,
    params: impl Params,
) -> ProductResult<Vec<ProductMemory>> {
    conn.prepare(&format!(
        "SELECT {COLUMNS} FROM product_memories {selection} ORDER BY updated_at_ms DESC, id"
    ))
    .and_then(|mut statement| {
        statement
            .query_map(params, |row| Ok(map_memory(row).ok()))?
            .filter_map(Result::transpose)
            .collect()
    })
    .map_err(db_err)
}

fn version_on(
    conn: &Connection,
    id: &MemoryId,
    number: u32,
) -> ProductResult<Option<MemoryVersion>> {
    conn.query_row(
        &format!(
            "SELECT {VERSION_COLUMNS} FROM product_memory_versions
             WHERE memory_id = ?1 AND number = ?2"
        ),
        params![id.as_str(), number],
        map_version,
    )
    .optional()
    .map_err(db_err)
}

fn map_memory(row: &Row<'_>) -> rusqlite::Result<ProductMemory> {
    Ok(ProductMemory {
        id: memory_id(row, 0)?,
        scope: MemoryScope::parse(&text(row, 1)?),
        project_id: ProjectId::new(text(row, 2)?).ok(),
        conversation_id: ConversationId::new(text(row, 3)?).ok(),
        content: map_content(row, 4)?,
        version: number(row, 7)?.unwrap_or(1) as u32,
        origin: MemoryAuthor::parse(&text(row, 8)?),
        state: MemoryState::parse(&text(row, 9)?),
        always: number(row, 10)?.unwrap_or_default() != 0,
        feedback: MemoryFeedback::parse(&text(row, 11)?),
        merged_into: MemoryId::new(text(row, 12)?).ok(),
        kept_apart: list(row, 13)?,
        provided_count: number(row, 14)?.unwrap_or_default() as u64,
        last_provided_at: number(row, 15)?,
        counted_since: number(row, 16)?.unwrap_or_default(),
        kept_at: number(row, 17)?,
        created_at: number(row, 18)?.unwrap_or_default(),
        updated_at: number(row, 19)?.unwrap_or_default(),
        revision: map_revision(row, 20)?,
    })
}

fn map_version(row: &Row<'_>) -> rusqlite::Result<MemoryVersion> {
    Ok(MemoryVersion {
        number: row.get(0)?,
        content: map_content(row, 1)?,
        author: MemoryAuthor::parse(&text(row, 4)?),
        conversation_id: ConversationId::new(text(row, 5)?).ok(),
        created_at: number(row, 6)?.unwrap_or_default(),
        restored_from: row.get(7)?,
        merged: list(row, 8)?,
    })
}

/// `first` is the column of the title.
fn map_content(row: &Row<'_>, first: usize) -> rusqlite::Result<MemoryContent> {
    Ok(MemoryContent {
        title: text(row, first)?,
        text: text(row, first + 1)?,
        tags: list(row, first + 2)?,
    })
}

fn memory_id(row: &Row<'_>, column: usize) -> rusqlite::Result<MemoryId> {
    MemoryId::new(row.get::<_, String>(column)?).map_err(invalid_id)
}

/// Empty if there is nothing.
fn text(row: &Row<'_>, column: usize) -> rusqlite::Result<String> {
    Ok(match row.get_ref(column)? {
        ValueRef::Null => String::new(),
        ValueRef::Integer(value) => value.to_string(),
        ValueRef::Real(value) => value.to_string(),
        ValueRef::Text(value) | ValueRef::Blob(value) => {
            String::from_utf8_lossy(value).into_owned()
        }
    })
}

fn number(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<i64>> {
    Ok(match row.get_ref(column)? {
        ValueRef::Integer(value) => Some(value.max(0)),
        ValueRef::Real(value) => Some((value as i64).max(0)),
        _ => None,
    })
}

/// Empty if it cannot be read.
fn list<T: DeserializeOwned>(row: &Row<'_>, column: usize) -> rusqlite::Result<Vec<T>> {
    Ok(serde_json::from_str(&text(row, column)?).unwrap_or_default())
}
