use std::sync::Arc;

use lilia_contracts::{
    Actor, AgentSessionRef, ConversationId, ExpectedRevision, IdempotencyKey, MemoryAuthor,
    MemoryContent, MemoryFeedback, MemoryId, MemoryScope, MemoryState, ProductCommandMeta,
    ProductConversation, ProductError, ProductMemory, Project, ProjectId, WorkflowRunId,
    default_workspace_project_id,
};
use lilia_product::{
    CommandError, CommandOutcome, CommandResult, CommandValue, MEMORY_MAX_CHARS,
    MEMORY_TITLE_MAX_CHARS, MEMORY_UNUSED_DAYS, MemoryChange, MemoryLikeness, MemoryMerge,
    MemoryPatch, MemoryPlace, NewMemory, ProductCommand, ProductService, is_memory_unused,
    memory_pairs, memory_use_unknown_since,
};
use lilia_storage::SqliteProductStore;

struct Bench {
    store: Arc<SqliteProductStore>,
    service: ProductService,
}

fn project_id(id: &str) -> ProjectId {
    ProjectId::new(id).unwrap()
}

fn conversation_id(id: &str) -> ConversationId {
    ConversationId::new(id).unwrap()
}

fn agent() -> Actor {
    Actor::Agent {
        session: AgentSessionRef::new("s-1").unwrap(),
    }
}

fn content(title: &str, text: &str) -> MemoryContent {
    MemoryContent {
        title: title.into(),
        text: text.into(),
        tags: Vec::new(),
    }
}

fn new_memory(place: MemoryPlace, text: &str) -> NewMemory {
    NewMemory {
        place,
        content: content("Title", text),
        always: false,
        source: None,
        is_extracted: false,
    }
}

fn say(text: &str) -> MemoryChange {
    MemoryChange::Edit(MemoryPatch {
        content: Some(content("Title", text)),
        ..MemoryPatch::default()
    })
}

fn refused_field(result: CommandResult) -> String {
    match result.unwrap_err() {
        CommandError::Product(ProductError::InvalidInput { field, .. }) => field,
        error => panic!("{error}"),
    }
}

fn assert_refused(result: CommandResult) {
    let error = result.unwrap_err();
    assert!(
        matches!(
            error,
            CommandError::Product(ProductError::InvalidState { .. })
        ),
        "{error}"
    );
}

impl Bench {
    /// With `c-1` in the project `p-1`, and `p-2`.
    fn new() -> Self {
        let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
        for id in ["p-1", "p-2"] {
            store
                .upsert_project(&Project::new(project_id(id), id).unwrap())
                .unwrap();
        }
        let conversation =
            ProductConversation::new(conversation_id("c-1"), project_id("p-1"), "c").unwrap();
        store.create_conversation(conversation).unwrap();
        Self {
            service: ProductService::new(store.clone()),
            store,
        }
    }

    fn execute_as(
        &self,
        actor: Actor,
        command: &ProductCommand,
        expected: Option<ExpectedRevision>,
    ) -> CommandResult {
        let key = uuid::Uuid::new_v4().to_string();
        let mut meta =
            ProductCommandMeta::create(key.clone(), IdempotencyKey::new(key).unwrap()).unwrap();
        meta.expected_revision = expected;
        meta.actor = Some(actor);
        self.service.execute(&meta, command)
    }

    fn create_as(&self, actor: Actor, new: NewMemory) -> CommandOutcome {
        self.execute_as(actor, &ProductCommand::CreateMemory(new), None)
            .unwrap()
    }

    fn write(&self, text: &str) -> ProductMemory {
        let new = new_memory(MemoryPlace::Global, text);
        self.create_as(Actor::User, new).memory().unwrap().clone()
    }

    fn try_change(&self, memory: &ProductMemory, change: MemoryChange) -> CommandResult {
        let id = memory.id.clone();
        let command = ProductCommand::ChangeMemory { id, change };
        self.execute_as(Actor::User, &command, Some(memory.revision.into()))
    }

    fn change(&self, memory: &ProductMemory, change: MemoryChange) -> ProductMemory {
        let outcome = self.try_change(memory, change).unwrap();
        outcome.memory().unwrap().clone()
    }

    fn try_merge(
        &self,
        keep: &ProductMemory,
        others: &[&ProductMemory],
        text: &str,
    ) -> CommandResult {
        let merge = MemoryMerge {
            keep: keep.id.clone(),
            content: content("Title", text),
            others: others
                .iter()
                .map(|other| (other.id.clone(), other.revision.into()))
                .collect(),
        };
        let command = ProductCommand::MergeMemories(merge);
        self.execute_as(Actor::User, &command, Some(keep.revision.into()))
    }

    fn undo(&self, id: &MemoryId, version: u32) -> CommandResult {
        let id = id.clone();
        let command = ProductCommand::UndoMemoryMerge { id, version };
        self.execute_as(Actor::User, &command, None)
    }

    fn read(&self, memory: &ProductMemory) -> ProductMemory {
        self.service.memory(&memory.id).unwrap()
    }

    fn found(&self, word: &str) -> Vec<MemoryId> {
        let found = self.service.search_memories(&[word], 10).unwrap();
        found.into_iter().map(|(id, _)| id).collect()
    }

    fn texts(&self, memory: &ProductMemory) -> Vec<String> {
        let versions = self.service.memory_versions(&memory.id, None, 50).unwrap();
        let mut versions = versions.items;
        versions.reverse();
        assert_eq!(
            versions.iter().map(|it| it.number).collect::<Vec<_>>(),
            (1..=versions.len() as u32).collect::<Vec<_>>()
        );
        versions.into_iter().map(|it| it.content.text).collect()
    }
}

#[test]
fn every_change_of_what_it_says_is_a_version_and_nothing_else_is() {
    let bench = Bench::new();
    let memory = bench.write("one");
    let memory = bench.change(&memory, say("two"));
    assert_eq!((memory.version, memory.revision.get()), (2, 2));

    let same = bench.try_change(&memory, say(" two ")).unwrap();
    assert!(same.events.is_empty());
    assert_eq!(same.memory().unwrap(), &memory);

    let patch = MemoryPatch {
        content: None,
        place: Some(MemoryPlace::Project(project_id("p-1"))),
        always: Some(true),
        feedback: Some(MemoryFeedback::Useful),
    };
    let moved = bench.change(&memory, MemoryChange::Edit(patch));
    assert_eq!(moved.scope, MemoryScope::Project);
    assert!(moved.always);
    assert_eq!(moved.feedback, MemoryFeedback::Useful);
    assert_eq!((moved.version, moved.revision.get()), (2, 3));

    let restored = bench.change(&moved, MemoryChange::Restore { version: 1 });
    assert_eq!(restored.content.text, "one");
    assert_eq!(bench.texts(&restored), ["one", "two", "one"]);
    let version = bench
        .service
        .memory_version(&memory.id, 3)
        .unwrap()
        .unwrap();
    assert_eq!(version.restored_from, Some(1));
    assert_eq!(version.author, MemoryAuthor::Manual);
}

#[test]
fn a_write_on_an_older_state_changes_nothing_and_returns_the_current_one() {
    let bench = Bench::new();
    let old = bench.write("one");
    let current = bench.change(&old, say("two"));
    for change in [
        say("three"),
        MemoryChange::Restore { version: 1 },
        MemoryChange::SetState(MemoryState::Disabled),
        MemoryChange::Delete,
    ] {
        let error = bench.try_change(&old, change.clone()).unwrap_err();
        assert_eq!(error.current_memory(), Some(&current));
        let id = old.id.clone();
        let command = ProductCommand::ChangeMemory { id, change };
        let unchecked = bench.execute_as(Actor::User, &command, None);
        assert_eq!(refused_field(unchecked), "expected_revision");
    }
    assert_eq!(bench.read(&old), current);
    assert_eq!(bench.texts(&old), ["one", "two"]);
}

#[test]
fn agents_and_workflows_only_add() {
    let bench = Bench::new();
    let memory = bench.write("one");
    let other = bench.write("two");
    let merged = bench.try_merge(&memory, &[&other], "one and two").unwrap();
    let memory = merged.memory().unwrap().clone();
    let third = bench.write("three");
    let id = memory.id.clone();
    let commands = [
        ProductCommand::ChangeMemory {
            id: id.clone(),
            change: say("taken over"),
        },
        ProductCommand::ChangeMemory {
            id: id.clone(),
            change: MemoryChange::Delete,
        },
        ProductCommand::MergeMemories(MemoryMerge {
            keep: id.clone(),
            content: content("Title", "taken over"),
            others: vec![(third.id.clone(), third.revision.into())],
        }),
        ProductCommand::UndoMemoryMerge {
            id: id.clone(),
            version: 2,
        },
    ];
    let workflow = Actor::Workflow {
        run: WorkflowRunId::new("r-1").unwrap(),
    };
    for actor in [agent(), workflow] {
        for command in &commands {
            let is_undo = matches!(command, ProductCommand::UndoMemoryMerge { .. });
            let revision = (!is_undo).then(|| memory.revision.into());
            assert_refused(bench.execute_as(actor.clone(), command, revision));
        }
    }
    assert_eq!(bench.read(&memory), memory);
    assert_eq!(bench.read(&third), third);
}

#[test]
fn what_an_agent_repeats_is_stored_once_and_changes_nothing() {
    let bench = Bench::new();
    let place = || MemoryPlace::Project(project_id("p-1"));
    let first = bench.create_as(agent(), new_memory(place(), "Use tabs"));
    let first = first.memory().unwrap().clone();
    assert_eq!(first.origin, MemoryAuthor::Agent);
    let off = bench.change(&first, MemoryChange::SetState(MemoryState::Disabled));

    let again = bench.create_as(agent(), new_memory(place(), " Use  tabs.\n"));
    assert!(again.events.is_empty());
    assert_eq!(again.memory(), Some(&off));

    // An extracted one has no title of its own.
    let mut titled = new_memory(place(), "Use tabs");
    titled.content.title = "Use tabs".into();
    titled.is_extracted = true;
    let extracted = bench.create_as(agent(), titled.clone());
    assert_eq!(extracted.memory(), Some(&off));

    titled.is_extracted = false;
    for different in [
        titled,
        new_memory(place(), "use tabs"),
        new_memory(place(), "Use tabs?"),
    ] {
        let other = bench.create_as(agent(), different);
        assert_ne!(other.memory().unwrap().id, first.id);
    }

    let elsewhere = [
        MemoryPlace::Project(project_id("p-2")),
        MemoryPlace::Conversation(conversation_id("c-1")),
        MemoryPlace::Global,
    ];
    for place in elsewhere {
        let other = bench.create_as(agent(), new_memory(place, "Use tabs"));
        assert_ne!(other.memory().unwrap().id, first.id);
    }
    let own = bench.create_as(Actor::User, new_memory(place(), "Use tabs"));
    assert_ne!(own.memory().unwrap().id, first.id);
    assert_eq!(bench.service.memories().unwrap().len(), 8);
    assert_eq!(bench.read(&first), off);
}

#[test]
fn a_memory_keeps_to_the_limits_unless_it_was_longer_before() {
    let bench = Bench::new();
    let memory = bench.write(&"字".repeat(MEMORY_MAX_CHARS));
    let too_long = "字".repeat(MEMORY_MAX_CHARS + 1);
    let edit = |content: MemoryContent| {
        MemoryChange::Edit(MemoryPatch {
            content: Some(content),
            ..MemoryPatch::default()
        })
    };
    for (written, field) in [
        (content("Title", &too_long), "text"),
        (content("Title", " \n"), "text"),
        (content("", "text"), "title"),
        (
            content(&"t".repeat(MEMORY_TITLE_MAX_CHARS + 1), "text"),
            "title",
        ),
    ] {
        let mut new = new_memory(MemoryPlace::Global, "");
        new.content = written.clone();
        let created = bench.execute_as(Actor::User, &ProductCommand::CreateMemory(new), None);
        assert_eq!(refused_field(created), field);
        assert_eq!(
            refused_field(bench.try_change(&memory, edit(written))),
            field
        );
    }
    assert_eq!(bench.read(&memory), memory);

    // As an older home can have it.
    let long = lilia_contracts::MemoryVersion {
        content: content("Title", &too_long),
        ..bench
            .service
            .memory_version(&memory.id, 1)
            .unwrap()
            .unwrap()
    };
    let old = ProductMemory {
        id: MemoryId::new("old").unwrap(),
        content: long.content.clone(),
        ..memory
    };
    bench
        .store
        .transact(|tx| tx.insert_memory(&old, &long))
        .unwrap();
    let renamed = bench.change(&old, edit(content("New title", &too_long)));
    assert_eq!(renamed.content.text, too_long);
    let short = bench.change(&renamed, say("short"));
    let restored = bench.change(&short, MemoryChange::Restore { version: 1 });
    assert_eq!(restored.content.text, too_long);
    assert_eq!(
        refused_field(bench.try_change(&restored, say(&format!("{too_long}!")))),
        "text"
    );
}

#[test]
fn the_index_follows_every_change_at_once() {
    let bench = Bench::new();
    let memory = bench.write("alpha");
    let ids = std::slice::from_ref(&memory.id);
    assert_eq!(bench.found("alpha"), ids);

    let mut memory = bench.change(&memory, say("beta"));
    assert!(bench.found("alpha").is_empty());
    assert_eq!(bench.found("beta"), ids);
    memory = bench.change(&memory, MemoryChange::Restore { version: 1 });
    assert_eq!(bench.found("alpha"), ids);
    assert!(bench.found("beta").is_empty());

    for state in [MemoryState::Disabled, MemoryState::Archived] {
        memory = bench.change(&memory, MemoryChange::SetState(state));
        assert!(bench.found("alpha").is_empty());
        memory = bench.change(&memory, say("gamma"));
        assert!(bench.found("gamma").is_empty());
        memory = bench.change(&memory, say("alpha"));
        memory = bench.change(&memory, MemoryChange::SetState(MemoryState::Active));
        assert_eq!(bench.found("alpha"), ids);
    }

    bench.try_change(&memory, MemoryChange::Delete).unwrap();
    assert!(bench.found("alpha").is_empty());
    // Search words are never read as search syntax.
    assert!(bench.found("al* OR \"x").is_empty());
}

#[test]
fn a_merge_keeps_one_and_its_undo_brings_back_all() {
    let bench = Bench::new();
    let keep = bench.write("alpha");
    let second = bench.write("beta");
    let third = bench.write("gamma");
    let third = bench.change(&third, MemoryChange::SetState(MemoryState::Disabled));

    let outcome = bench
        .try_merge(&keep, &[&second, &third], "alpha beta gamma")
        .unwrap();
    assert_eq!(outcome.events.len(), 3);
    let kept = outcome.memory().unwrap().clone();
    assert_eq!(kept.version, 2);
    for other in [&second, &third] {
        let other = bench.read(other);
        assert_eq!(other.state, MemoryState::Archived);
        assert_eq!(other.merged_into.as_ref(), Some(&keep.id));
    }
    assert_eq!(bench.found("beta"), std::slice::from_ref(&keep.id));

    let undone = bench.undo(&keep.id, 2).unwrap();
    let CommandValue::MergeUndone {
        restored,
        content_restored,
        ..
    } = &undone.value
    else {
        panic!("{undone:?}");
    };
    assert_eq!((restored.len(), *content_restored), (2, true));
    assert_eq!(bench.read(&keep).content.text, "alpha");
    assert_eq!(bench.read(&second).state, MemoryState::Active);
    assert_eq!(bench.read(&third).state, MemoryState::Disabled);
    assert_eq!(bench.read(&second).merged_into, None);
    assert_eq!(bench.found("beta"), std::slice::from_ref(&second.id));
    assert_eq!(bench.texts(&keep), ["alpha", "alpha beta gamma", "alpha"]);

    let before = bench.service.memories().unwrap();
    assert_refused(bench.undo(&keep.id, 2));
    assert!(bench.undo(&keep.id, 1).is_err());
    assert_eq!(bench.service.memories().unwrap(), before);
}

#[test]
fn undoing_a_merge_leaves_later_changes_alone() {
    let bench = Bench::new();
    let keep = bench.write("alpha");
    let [second, third, fourth] = ["beta", "gamma", "delta"].map(|text| bench.write(text));
    bench
        .try_merge(&keep, &[&second, &third, &fourth], "all")
        .unwrap();
    bench.change(&bench.read(&keep), say("all, and more"));
    let switched = MemoryChange::SetState(MemoryState::Disabled);
    let second = bench.change(&bench.read(&second), switched);
    assert_eq!(second.merged_into, None);
    bench
        .try_change(&bench.read(&third), MemoryChange::Delete)
        .unwrap();

    let undone = bench.undo(&keep.id, 2).unwrap();
    let CommandValue::MergeUndone {
        restored,
        content_restored,
        ..
    } = &undone.value
    else {
        panic!("{undone:?}");
    };
    assert_eq!((restored.len(), *content_restored), (1, false));
    assert_eq!(bench.read(&keep).content.text, "all, and more");
    assert_eq!(bench.read(&second), second);
    assert_eq!(bench.read(&fourth).state, MemoryState::Active);
    assert!(bench.service.memory(&third.id).is_err());
}

#[test]
fn merges_are_undone_from_the_newest_on() {
    let bench = Bench::new();
    let keep = bench.write("alpha");
    let second = bench.write("beta");
    let third = bench.write("gamma");
    bench.try_merge(&keep, &[&second], "alpha beta").unwrap();
    bench.undo(&keep.id, 2).unwrap();
    let again = [&keep, &second].map(|memory| bench.read(memory));
    bench
        .try_merge(&again[0], &[&again[1]], "alpha beta again")
        .unwrap();
    bench
        .try_merge(&bench.read(&keep), &[&third], "all")
        .unwrap();

    let before = bench.service.memories().unwrap();
    assert_refused(bench.undo(&keep.id, 2));
    assert_refused(bench.undo(&keep.id, 4));
    assert_eq!(bench.service.memories().unwrap(), before);

    bench.undo(&keep.id, 5).unwrap();
    assert_eq!(bench.read(&keep).content.text, "alpha beta again");
    assert_refused(bench.undo(&keep.id, 2));
    bench.undo(&keep.id, 4).unwrap();
    assert_eq!(bench.read(&keep).content.text, "alpha");
    assert_refused(bench.undo(&keep.id, 2));
    for memory in [&second, &third] {
        assert_eq!(bench.read(memory).state, MemoryState::Active);
    }
}

#[test]
fn a_merge_undone_after_its_project_was_deleted_switches_nothing_on() {
    let bench = Bench::new();
    let [keep, second] = ["alpha", "beta"].map(|text| {
        let new = new_memory(MemoryPlace::Project(project_id("p-1")), text);
        bench.create_as(Actor::User, new).memory().unwrap().clone()
    });
    bench.try_merge(&keep, &[&second], "both").unwrap();
    bench.store.delete_project(&project_id("p-1")).unwrap();

    bench.undo(&keep.id, 2).unwrap();
    for (memory, text) in [(&keep, "alpha"), (&second, "beta")] {
        let memory = bench.read(memory);
        assert_eq!(memory.state, MemoryState::Disabled);
        assert_eq!(memory.merged_into, None);
        assert_eq!(memory.content.text, text);
    }
}

#[test]
fn what_a_deleted_memory_said_is_in_no_stored_result() {
    let bench = Bench::new();
    let other = bench.write("stays");
    let create = ProductCommand::CreateMemory(new_memory(MemoryPlace::Global, "SECRET"));
    let mut meta = ProductCommandMeta::create("one", IdempotencyKey::new("one").unwrap()).unwrap();
    meta.actor = Some(Actor::User);
    let created = bench.service.execute(&meta, &create).unwrap();
    let memory = created.memory().unwrap().clone();
    let memory = bench.change(&memory, say("SECRET changed"));
    bench.try_merge(&other, &[&memory], "both").unwrap();
    bench.undo(&other.id, 2).unwrap();
    bench
        .try_change(&bench.read(&memory), MemoryChange::Delete)
        .unwrap();

    let stored = |id: &MemoryId| {
        let read = |tx: &lilia_storage::ProductTx<'_>| tx.command_results_that_name(id.as_str());
        bench.store.transact(read).unwrap()
    };
    let results = stored(&memory.id);
    assert!(!results.is_empty());
    assert!(results.iter().all(|(_, json)| !json.contains("SECRET")));
    assert!(
        stored(&other.id)
            .iter()
            .any(|(_, json)| json.contains("stays"))
    );

    // The repeated command must not bring it back.
    bench.service.execute(&meta, &create).unwrap_err();
    assert_eq!(bench.service.memories().unwrap().len(), 1);
}

#[test]
fn a_merge_that_is_not_possible_changes_nothing() {
    let bench = Bench::new();
    let keep = bench.write("alpha");
    let second = bench.write("beta");
    let old = bench.write("gamma");
    let third = bench.change(&old, say("gamma, changed"));
    let archived = MemoryChange::SetState(MemoryState::Archived);
    let archived = bench.change(&bench.write("delta"), archived);
    let disabled = MemoryChange::SetState(MemoryState::Disabled);
    let disabled = bench.change(&bench.write("zeta"), disabled);
    let [here, there] = ["p-1", "p-2"].map(|id| {
        let new = new_memory(MemoryPlace::Project(project_id(id)), "eta");
        bench.create_as(Actor::User, new).memory().unwrap().clone()
    });
    let mut gone = bench.write("epsilon");
    bench.try_change(&gone, MemoryChange::Delete).unwrap();
    gone.revision = second.revision;
    let before = bench.service.memories().unwrap();

    let stale = bench.try_merge(&keep, &[&second, &old], "all").unwrap_err();
    assert_eq!(stale.current_memory(), Some(&third));
    let too_long = "x".repeat(MEMORY_MAX_CHARS + 1);
    for result in [
        bench.try_merge(&keep, &[&second, &archived], "all"),
        bench.try_merge(&archived, &[&second], "all"),
        bench.try_merge(&disabled, &[&second], "all"),
        bench.try_merge(&here, &[&there], "all"),
        bench.try_merge(&here, &[&second], "all"),
        bench.try_merge(&keep, &[&second, &gone], "all"),
        bench.try_merge(&keep, &[&second, &second], "all"),
        bench.try_merge(&keep, &[&second, &keep], "all"),
        bench.try_merge(&keep, &[&second], &too_long),
        bench.try_merge(&keep, &[], "all"),
    ] {
        result.unwrap_err();
    }
    assert_eq!(bench.service.memories().unwrap(), before);
}

#[test]
fn deleting_one_that_took_in_others_leaves_them_archived_and_free() {
    let bench = Bench::new();
    let keep = bench.write("alpha");
    let second = bench.write("beta");
    let merged = bench.try_merge(&keep, &[&second], "both").unwrap();
    let kept = merged.memory().unwrap().clone();
    bench.try_change(&kept, MemoryChange::Delete).unwrap();
    assert!(bench.service.memory(&keep.id).is_err());
    assert_eq!(bench.service.memory_version(&keep.id, 1).unwrap(), None);

    let second = bench.read(&second);
    assert_eq!(second.state, MemoryState::Archived);
    assert_eq!(second.merged_into, None);
    let back = bench.change(&second, MemoryChange::SetState(MemoryState::Active));
    assert_eq!(back.content.text, "beta");
}

#[test]
fn memories_kept_apart_are_remembered_once() {
    let bench = Bench::new();
    let memory = bench.write("alpha");
    let other = bench.write("beta");
    let apart = MemoryChange::KeepApart(vec![other.id.clone(), memory.id.clone()]);
    let kept = bench.change(&memory, apart.clone());
    assert_eq!(kept.kept_apart, [other.id]);
    assert_eq!(kept.version, 1);
    assert!(bench.try_change(&kept, apart).unwrap().events.is_empty());
    let unknown = MemoryChange::KeepApart(vec![MemoryId::new("gone").unwrap()]);
    bench.try_change(&kept, unknown).unwrap_err();
}

#[test]
fn memories_that_may_need_tidying_are_found() {
    use MemoryLikeness::{Conflict, Duplicate};
    let bench = Bench::new();
    let write = |place, text: &str| {
        let new = new_memory(place, text);
        bench.create_as(Actor::User, new).memory().unwrap().clone()
    };
    let rule = "Always use npm for frontend workspace builds";
    let first = write(MemoryPlace::Global, rule);
    let same = write(MemoryPlace::Global, "For frontend workspace builds use npm");
    let opposite = write(
        MemoryPlace::Global,
        "Never use npm for frontend workspace builds",
    );
    write(MemoryPlace::Project(project_id("p-1")), rule);
    let paused = write(MemoryPlace::Global, rule);
    bench.change(&paused, MemoryChange::SetState(MemoryState::Disabled));
    let by_age = [&first, &same, &opposite].map(|memory| memory.id.clone());
    let found = || {
        let mut memories = bench.service.memories().unwrap();
        for memory in &mut memories {
            let at = by_age.iter().position(|id| *id == memory.id);
            memory.updated_at = at.map_or(0, |at| at as i64 + 1);
        }
        let pairs = memory_pairs(&memories, || false).unwrap();
        assert!(!pairs.is_partial);
        let found = pairs.items.into_iter().map(|pair| {
            let mut ids = [pair.newer, pair.older];
            ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            (ids, pair.likeness)
        });
        let mut found: Vec<_> = found.collect();
        found.sort_by_key(|(ids, _)| ids.each_ref().map(|id| id.as_str().to_owned()));
        found
    };
    let expected = |pairs: &[(&ProductMemory, &ProductMemory, MemoryLikeness)]| {
        let mut pairs: Vec<_> = pairs
            .iter()
            .map(|(a, b, likeness)| {
                let mut ids = [a.id.clone(), b.id.clone()];
                ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
                (ids, *likeness)
            })
            .collect();
        pairs.sort_by_key(|(ids, _)| ids.each_ref().map(|id| id.as_str().to_owned()));
        pairs
    };
    let conflicts = [(&first, &opposite, Conflict), (&same, &opposite, Conflict)];
    let all = [&[(&first, &same, Duplicate)], &conflicts[..]].concat();
    assert_eq!(found(), expected(&all));
    bench.change(&first, MemoryChange::KeepApart(vec![same.id.clone()]));
    assert_eq!(found(), expected(&conflicts));
    assert_eq!(
        memory_pairs(&bench.service.memories().unwrap(), || true),
        None
    );
}

#[test]
fn a_memory_counts_as_unused_only_after_it_was_watched_for_long() {
    let bench = Bench::new();
    let mut memory = bench.write("alpha");
    let start = memory.counted_since;
    let days = |days: i64| start + days * 86_400_000;
    let state = |memory: &ProductMemory, now| {
        let unknown = memory_use_unknown_since(std::slice::from_ref(memory), now) == Some(start);
        (unknown, is_memory_unused(memory, now))
    };
    assert_eq!(state(&memory, days(MEMORY_UNUSED_DAYS) - 1), (true, false));
    assert_eq!(state(&memory, days(MEMORY_UNUSED_DAYS)), (false, true));
    memory.last_provided_at = Some(days(20));
    assert_eq!(state(&memory, days(100)), (false, false));
    assert_eq!(state(&memory, days(110)), (false, true));

    let kept = bench.change(&bench.read(&memory), MemoryChange::KeepUnused);
    assert_eq!((kept.version, kept.updated_at), (1, memory.updated_at));
    let kept_at = kept.kept_at.unwrap();
    let mut old = kept.clone();
    old.counted_since = kept_at - 200 * 86_400_000;
    assert_eq!(state(&old, kept_at), (false, false));
    assert_eq!(bench.read(&kept), kept);

    memory.always = true;
    assert_eq!(state(&memory, days(300)), (false, false));
}

#[test]
fn a_memory_only_goes_where_there_is_something() {
    let bench = Bench::new();
    let memory = bench.write("alpha");
    for place in [
        MemoryPlace::Project(project_id("gone")),
        MemoryPlace::Conversation(conversation_id("gone")),
    ] {
        let new = ProductCommand::CreateMemory(new_memory(place.clone(), "beta"));
        bench.execute_as(Actor::User, &new, None).unwrap_err();
        let patch = MemoryPatch {
            place: Some(place),
            ..MemoryPatch::default()
        };
        bench
            .try_change(&memory, MemoryChange::Edit(patch))
            .unwrap_err();
    }
    assert_eq!(bench.service.memories().unwrap(), [memory]);
    let own = new_memory(MemoryPlace::Conversation(conversation_id("c-1")), "beta");
    let own = bench.create_as(Actor::User, own);
    assert_eq!(own.memory().unwrap().project_id, Some(project_id("p-1")));
}

#[test]
fn a_deleted_project_leaves_its_memories_switched_off_in_the_default_workspace() {
    let bench = Bench::new();
    let write = |place, text| {
        let new = new_memory(place, text);
        bench.create_as(Actor::User, new).memory().unwrap().clone()
    };
    let place = || MemoryPlace::Project(project_id("p-1"));
    let active = write(place(), "alpha");
    let archived = write(place(), "beta");
    let archived = bench.change(&archived, MemoryChange::SetState(MemoryState::Archived));
    let own = write(
        MemoryPlace::Conversation(conversation_id("c-1")),
        "for the conversation",
    );
    let elsewhere = write(MemoryPlace::Project(project_id("p-2")), "gamma");

    bench.store.delete_project(&project_id("p-1")).unwrap();

    let default = Some(default_workspace_project_id());
    for (memory, state) in [
        (&active, MemoryState::Disabled),
        (&archived, MemoryState::Archived),
        (&own, MemoryState::Active),
    ] {
        let now = bench.read(memory);
        assert_eq!((&now.project_id, now.state), (&default, state));
        assert_eq!(now.scope, memory.scope);
        assert_eq!(now.content, memory.content);
        assert_eq!(now.revision.get(), memory.revision.get() + 1);
    }
    assert!(bench.found("alpha").is_empty());
    assert_eq!(bench.read(&elsewhere), elsewhere);
}
