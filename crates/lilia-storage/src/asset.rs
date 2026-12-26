//! Project assets and their versions. This module stores what it is given; the rules are in
//! `lilia-product`.

use lilia_contracts::{
    AssetUsage, AssetVersion, ProductError, ProductResult, ProductRevision, ProjectAsset,
    ProjectAssetId, ProjectId,
};
use rusqlite::{Connection, OptionalExtension, Params, Row, params};

use crate::product::{db_err, decode_json, encode_json, invalid_id};
use crate::product_tx::map_revision;
use crate::{ProductTx, SqliteProductStore, ensure_expected_revision};

/// Every asset with its newest version.
const ASSETS: &str = "SELECT a.id, a.project_id, a.usage, a.sort_order, a.revision,
       v.number, v.content_json, v.author_json, v.created_at, v.restored_from
     FROM project_assets a
     JOIN project_asset_versions v ON v.asset_id = a.id AND v.number =
       (SELECT MAX(number) FROM project_asset_versions WHERE asset_id = a.id)";
const VERSION_COLUMNS: &str = "number, content_json, author_json, created_at, restored_from";

impl SqliteProductStore {
    pub fn get_asset(&self, id: &ProjectAssetId) -> ProductResult<ProjectAsset> {
        self.with_conn(|conn| asset_on(conn, id))?
            .ok_or_else(|| ProductError::NotFound {
                entity: "project_asset".into(),
                id: id.as_str().into(),
            })
    }

    /// Of all projects, without those that cannot be read.
    pub fn list_assets(&self) -> ProductResult<Vec<ProjectAsset>> {
        self.with_conn(|conn| read_assets(conn, "ORDER BY a.id", []))
    }

    /// As [`ProductTx::project_assets`].
    pub fn list_project_assets(&self, project_id: &ProjectId) -> ProductResult<Vec<ProjectAsset>> {
        self.with_conn(|conn| project_assets_on(conn, project_id))
    }

    /// Those that [`Self::list_project_assets`] leaves out, with their revisions.
    pub fn list_unreadable_assets(
        &self,
        project_id: &ProjectId,
    ) -> ProductResult<Vec<(ProjectAssetId, ProductRevision)>> {
        self.with_conn(|conn| {
            let readable = project_assets_on(conn, project_id)?;
            let mut all = conn
                .prepare(
                    "SELECT id, revision FROM project_assets WHERE project_id = ?1
                     ORDER BY sort_order, id",
                )
                .and_then(|mut statement| {
                    statement
                        .query_map(params![project_id.as_str()], |row| {
                            let id = ProjectAssetId::new(row.get::<_, String>(0)?);
                            Ok((id.map_err(invalid_id)?, map_revision(row, 1)?))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .map_err(db_err)?;
            all.retain(|(id, _)| readable.iter().all(|asset| &asset.id != id));
            Ok(all)
        })
    }

    /// See [`ProductTx::asset_version`].
    pub fn get_asset_version(
        &self,
        id: &ProjectAssetId,
        number: u32,
    ) -> ProductResult<Option<AssetVersion>> {
        self.with_conn(|conn| version_on(conn, id, number))
    }

    /// At most `limit` versions below `before`, the newest first, without those that cannot be
    /// read, and whether there are more below them.
    pub fn list_asset_versions(
        &self,
        id: &ProjectAssetId,
        before: Option<u32>,
        limit: u32,
    ) -> ProductResult<(Vec<AssetVersion>, bool)> {
        self.with_conn(|conn| {
            conn.prepare(&format!(
                "SELECT {VERSION_COLUMNS} FROM project_asset_versions
                 WHERE asset_id = ?1 AND number < ?2 ORDER BY number DESC"
            ))
            .and_then(|mut statement| {
                let before = before.map_or(i64::MAX, i64::from);
                statement
                    .query_map(params![id.as_str(), before], |row| {
                        Ok(map_version(row, 0).ok())
                    })?
                    .filter_map(Result::transpose)
                    .take(limit as usize + 1)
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
    pub fn asset(&self, id: &ProjectAssetId) -> ProductResult<Option<ProjectAsset>> {
        asset_on(self.conn, id)
    }

    /// Also of an asset that cannot be read.
    pub fn asset_revision(&self, id: &ProjectAssetId) -> ProductResult<Option<ProductRevision>> {
        self.conn
            .query_row(
                "SELECT revision FROM project_assets WHERE id = ?1",
                params![id.as_str()],
                |row| map_revision(row, 0),
            )
            .optional()
            .map_err(db_err)
    }

    /// In their order, without those that cannot be read.
    pub fn project_assets(&self, project_id: &ProjectId) -> ProductResult<Vec<ProjectAsset>> {
        project_assets_on(self.conn, project_id)
    }

    pub fn asset_version(
        &self,
        id: &ProjectAssetId,
        number: u32,
    ) -> ProductResult<Option<AssetVersion>> {
        version_on(self.conn, id, number)
    }

    /// The place after the last asset of the project.
    pub fn next_asset_order(&self, project_id: &ProjectId) -> ProductResult<i64> {
        self.conn
            .query_row(
                "SELECT COALESCE(MAX(sort_order) + 1, 0) FROM project_assets WHERE project_id = ?1",
                params![project_id.as_str()],
                |row| row.get(0),
            )
            .map_err(db_err)
    }

    pub fn insert_asset(&self, asset: &ProjectAsset) -> ProductResult<()> {
        self.conn
            .execute(
                "INSERT INTO project_assets(id, project_id, usage, sort_order, revision)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    asset.id.as_str(),
                    asset.project_id.as_str(),
                    usage_to_str(asset.usage),
                    asset.sort_order,
                    asset.revision.get() as i64,
                ],
            )
            .map_err(db_err)?;
        self.insert_version(asset)
    }

    /// Stores `asset` if the stored one still has the revision `expected`, and gives it the next
    /// one. A current version with a new number is added to the others.
    pub fn update_asset(
        &self,
        mut asset: ProjectAsset,
        expected: ProductRevision,
    ) -> ProductResult<ProjectAsset> {
        let stored = self
            .asset(&asset.id)?
            .ok_or_else(|| ProductError::NotFound {
                entity: "project_asset".into(),
                id: asset.id.as_str().into(),
            })?;
        ensure_expected_revision(expected.into(), stored.revision)?;
        asset.revision = expected.next();
        self.conn
            .execute(
                "UPDATE project_assets SET usage = ?2, sort_order = ?3, revision = ?4 WHERE id = ?1",
                params![
                    asset.id.as_str(),
                    usage_to_str(asset.usage),
                    asset.sort_order,
                    asset.revision.get() as i64,
                ],
            )
            .map_err(db_err)?;
        if asset.current.number != stored.current.number {
            self.insert_version(&asset)?;
        }
        Ok(asset)
    }

    /// As [`Self::renumber_task`].
    pub fn renumber_asset(&self, id: &ProjectAssetId, sort_order: i64) -> ProductResult<()> {
        self.conn
            .execute(
                "UPDATE project_assets SET sort_order = ?2 WHERE id = ?1",
                params![id.as_str(), sort_order],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Deletes an asset with all its versions. The tasks that name it stay, lose the reference and
    /// have their revisions raised. Returns them.
    pub fn delete_asset(
        &self,
        id: &ProjectAssetId,
    ) -> ProductResult<Vec<(String, ProductRevision)>> {
        let tasks = self.raise_revisions(
            "UPDATE tasks SET
               principle_ids_json = (
                 SELECT json_group_array(value) FROM (
                   SELECT value FROM json_each(principle_ids_json)
                   WHERE value <> ?1 ORDER BY key
                 )
               ),
               revision = revision + 1
             WHERE CASE WHEN json_valid(principle_ids_json)
               THEN EXISTS(SELECT 1 FROM json_each(principle_ids_json) WHERE value = ?1)
             END
             RETURNING id, revision",
            id.as_str(),
        )?;
        self.conn
            .execute(
                "DELETE FROM project_assets WHERE id = ?1",
                params![id.as_str()],
            )
            .map_err(db_err)?;
        Ok(tasks)
    }

    /// Puts the assets of `from` behind those of `to`, in their order, and switches them off.
    pub(crate) fn move_assets(&self, from: &ProjectId, to: &ProjectId) -> ProductResult<()> {
        self.conn
            .execute(
                "WITH moved AS (
                   SELECT id, ROW_NUMBER() OVER (ORDER BY sort_order, id)
                     + (SELECT COALESCE(MAX(sort_order), -1) FROM project_assets
                        WHERE project_id = ?2) AS place
                   FROM project_assets WHERE project_id = ?1
                 )
                 UPDATE project_assets SET
                   project_id = ?2, usage = 'disabled', sort_order = moved.place,
                   revision = revision + 1
                 FROM moved WHERE project_assets.id = moved.id",
                params![from.as_str(), to.as_str()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    fn insert_version(&self, asset: &ProjectAsset) -> ProductResult<()> {
        let version = &asset.current;
        self.conn
            .execute(
                "INSERT INTO project_asset_versions(
                   asset_id, number, content_json, author_json, created_at, restored_from
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    asset.id.as_str(),
                    version.number,
                    encode_json(&version.content)?,
                    encode_json(&version.author)?,
                    version.created_at,
                    version.restored_from,
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }
}

fn asset_on(conn: &Connection, id: &ProjectAssetId) -> ProductResult<Option<ProjectAsset>> {
    conn.query_row(
        &format!("{ASSETS} WHERE a.id = ?1"),
        params![id.as_str()],
        map_asset,
    )
    .optional()
    .map_err(db_err)
}

fn project_assets_on(
    conn: &Connection,
    project_id: &ProjectId,
) -> ProductResult<Vec<ProjectAsset>> {
    read_assets(
        conn,
        "WHERE a.project_id = ?1 ORDER BY a.sort_order, a.id",
        params![project_id.as_str()],
    )
}

fn read_assets(
    conn: &Connection,
    selection: &str,
    params: impl Params,
) -> ProductResult<Vec<ProjectAsset>> {
    conn.prepare(&format!("{ASSETS} {selection}"))
        .and_then(|mut statement| {
            statement
                .query_map(params, |row| Ok(map_asset(row).ok()))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map(|assets| assets.into_iter().flatten().collect())
        .map_err(db_err)
}

fn version_on(
    conn: &Connection,
    id: &ProjectAssetId,
    number: u32,
) -> ProductResult<Option<AssetVersion>> {
    conn.query_row(
        &format!(
            "SELECT {VERSION_COLUMNS} FROM project_asset_versions
             WHERE asset_id = ?1 AND number = ?2"
        ),
        params![id.as_str(), number],
        |row| map_version(row, 0),
    )
    .optional()
    .map_err(db_err)
}

fn map_asset(row: &Row<'_>) -> rusqlite::Result<ProjectAsset> {
    Ok(ProjectAsset {
        id: ProjectAssetId::new(row.get::<_, String>(0)?).map_err(invalid_id)?,
        project_id: ProjectId::new(row.get::<_, String>(1)?).map_err(invalid_id)?,
        usage: usage_from_str(&row.get::<_, String>(2)?),
        sort_order: row.get(3)?,
        revision: map_revision(row, 4)?,
        current: map_version(row, 5)?,
    })
}

/// `first` is the column of the number.
fn map_version(row: &Row<'_>, first: usize) -> rusqlite::Result<AssetVersion> {
    Ok(AssetVersion {
        number: row.get(first)?,
        content: decode_json(&row.get::<_, String>(first + 1)?)?,
        author: decode_json(&row.get::<_, String>(first + 2)?)?,
        created_at: row.get(first + 3)?,
        restored_from: row.get(first + 4)?,
    })
}

fn usage_to_str(usage: AssetUsage) -> &'static str {
    match usage {
        AssetUsage::Always => "always",
        AssetUsage::WithTask => "with_task",
        AssetUsage::Disabled => "disabled",
    }
}

/// One that is not known gives the agent nothing.
fn usage_from_str(usage: &str) -> AssetUsage {
    match usage {
        "always" => AssetUsage::Always,
        "with_task" => AssetUsage::WithTask,
        _ => AssetUsage::Disabled,
    }
}
