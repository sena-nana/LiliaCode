use std::sync::Arc;

use lilia_contracts::{
    Actor, AgentSessionRef, AssetContent, AssetUsage, DesignPrinciple, Diagram, DiagramEdge,
    DiagramNode, ExpectedRevision, IdempotencyKey, ProductCommandMeta, ProductEntityKind,
    ProductError, ProductEvent, ProductTask, Project, ProjectArchiveState, ProjectAsset,
    ProjectAssetId, ProjectId, default_workspace_project_id,
};
use lilia_product::{
    ASSET_TITLE_MAX_CHARS, AssetChange, AssetField, AssetPatch, CommandError, CommandResult,
    CommandValue, DIAGRAM_MAX_CHARS, DIAGRAM_MAX_EDGES, DIAGRAM_MAX_NODES, NewAsset, NewTask,
    PRINCIPLE_MAX_CHARS, ProductCommand, ProductService, TaskChange, asset_changes,
};
use lilia_storage::{HomeWriter, LiliaDataPaths, SqliteProductStore, WriterRole};

struct Bench {
    store: Arc<SqliteProductStore>,
    service: ProductService,
}

fn project_id(id: &str) -> ProjectId {
    ProjectId::new(id).unwrap()
}

fn agent() -> Actor {
    Actor::Agent {
        session: AgentSessionRef::new("s-1").unwrap(),
    }
}

fn principle(title: &str, text: &str) -> DesignPrinciple {
    DesignPrinciple {
        title: title.into(),
        text: text.into(),
        ..Default::default()
    }
}

fn edit(principle: DesignPrinciple) -> AssetChange {
    AssetChange::Edit(AssetPatch {
        content: Some(AssetContent::DesignPrinciple(principle)),
        usage: None,
    })
}

fn use_it(usage: AssetUsage) -> AssetChange {
    AssetChange::Edit(AssetPatch {
        content: None,
        usage: Some(usage),
    })
}

fn after(asset: Option<&ProjectAsset>) -> AssetChange {
    AssetChange::Reorder {
        after: asset.map(|asset| asset.id.clone()),
    }
}

fn text(asset: &ProjectAsset) -> &str {
    &asset.current.content.as_principle().unwrap().text
}

fn refused_field(result: CommandResult) -> String {
    match result.unwrap_err() {
        CommandError::Product(ProductError::InvalidInput { field, .. }) => field,
        error => panic!("{error}"),
    }
}

fn actions(events: &[ProductEvent]) -> Vec<(&str, &str, &str)> {
    events
        .iter()
        .map(|event| {
            (
                event.entity.as_str(),
                event.entity_id.as_str(),
                event.action.as_str(),
            )
        })
        .collect()
}

impl Bench {
    fn new() -> Self {
        Self::on(Arc::new(SqliteProductStore::open_in_memory().unwrap()))
    }

    fn on(store: Arc<SqliteProductStore>) -> Self {
        for id in ["p-1", "p-2"] {
            store
                .upsert_project(&Project::new(project_id(id), id).unwrap())
                .unwrap();
        }
        Self {
            service: ProductService::new(store.clone()),
            store,
        }
    }

    fn execute_as(
        &self,
        actor: Actor,
        key: &str,
        command: &ProductCommand,
        expected: Option<ExpectedRevision>,
    ) -> CommandResult {
        let mut meta = ProductCommandMeta::create(key, IdempotencyKey::new(key).unwrap()).unwrap();
        meta.expected_revision = expected;
        meta.actor = Some(actor);
        self.service.execute(&meta, command)
    }

    fn execute(
        &self,
        command: ProductCommand,
        expected: Option<ExpectedRevision>,
    ) -> CommandResult {
        let key = uuid::Uuid::new_v4().to_string();
        self.execute_as(Actor::User, &key, &command, expected)
    }

    fn try_create(&self, project: &str, principle: DesignPrinciple) -> CommandResult {
        let new = NewAsset {
            project_id: project_id(project),
            content: AssetContent::DesignPrinciple(principle),
            usage: AssetUsage::WithTask,
        };
        self.execute(ProductCommand::CreateAsset(new), None)
    }

    fn asset(&self, title: &str) -> ProjectAsset {
        let outcome = self.try_create("p-1", principle(title, "text")).unwrap();
        outcome.asset().unwrap().clone()
    }

    fn try_change(&self, asset: &ProjectAsset, change: AssetChange) -> CommandResult {
        let id = asset.id.clone();
        self.execute(
            ProductCommand::ChangeAsset { id, change },
            Some(asset.revision.into()),
        )
    }

    fn change(&self, asset: &ProjectAsset, change: AssetChange) -> ProjectAsset {
        let outcome = self.try_change(asset, change).unwrap();
        outcome.asset().unwrap().clone()
    }

    fn task(&self) -> ProductTask {
        let new = NewTask::new(project_id("p-1"), "Task");
        let outcome = self.execute(ProductCommand::CreateTask(new), None).unwrap();
        outcome.task().unwrap().clone()
    }

    fn choose(&self, task: &ProductTask, chosen: &[&ProjectAsset]) -> CommandResult {
        let ids = chosen.iter().map(|asset| asset.id.clone()).collect();
        self.execute(
            ProductCommand::ChangeTask {
                id: task.id.clone(),
                change: TaskChange::SetPrinciples(ids),
            },
            Some(task.revision.into()),
        )
    }

    fn titles(&self, project: &str) -> Vec<String> {
        let assets = self.service.assets_in_project(&project_id(project));
        let title = |asset: &ProjectAsset| asset.title().to_owned();
        assets.unwrap().iter().map(title).collect()
    }
}

#[test]
fn every_edit_of_the_content_is_a_version_with_its_author() {
    let bench = Bench::new();
    let mut full = principle("  One way in ", " Write through the service.\n");
    full.scope = " everything that writes ".into();
    let created = bench.try_create("p-1", full).unwrap();
    let asset = created.asset().unwrap().clone();
    assert_eq!(asset.title(), "One way in");
    assert_eq!(text(&asset), "Write through the service.");
    assert_eq!((asset.current.number, asset.revision.get()), (1, 1));

    let command = ProductCommand::ChangeAsset {
        id: asset.id.clone(),
        change: edit(principle("One way in", "Only through the service.")),
    };
    let expected = Some(asset.revision.into());
    let edited = bench.execute_as(agent(), "k", &command, expected).unwrap();
    assert_eq!(edited.events.len(), 1);
    assert_eq!(edited.events[0].action, "edited");
    assert_eq!(edited.events[0].actor, Some(agent()));
    let edited = edited.asset().unwrap().clone();
    assert_eq!((edited.current.number, edited.revision.get()), (2, 2));
    assert_eq!(edited.current.author, agent());
    assert_eq!(bench.service.asset(&asset.id).unwrap(), edited);

    // When it is given to the agent is no part of what it says.
    let usage = bench
        .try_change(&edited, use_it(AssetUsage::Always))
        .unwrap();
    assert_eq!(usage.events[0].action, "usage_changed");
    let usage = usage.asset().unwrap().clone();
    assert_eq!(usage.usage, AssetUsage::Always);
    assert_eq!(usage.current, edited.current);

    let same = edit(principle("One way in ", "Only through the service. "));
    let same = bench.try_change(&usage, same).unwrap();
    assert!(same.events.is_empty());
    assert_eq!(same.asset(), Some(&usage));

    let versions = bench.service.asset_versions(&asset.id, None, 10).unwrap();
    assert_eq!(versions.items, [edited.current, asset.current]);
    assert!(!versions.has_older);
}

#[test]
fn a_write_on_an_older_state_changes_nothing_and_returns_the_current_one() {
    let bench = Bench::new();
    let read = bench.asset("A");
    let current = bench.change(&read, edit(principle("A", "newer")));
    for change in [
        edit(principle("A", "from the old state")),
        use_it(AssetUsage::Disabled),
        AssetChange::Restore { version: 1 },
        after(None),
        AssetChange::Delete,
    ] {
        let error = bench.try_change(&read, change).unwrap_err();
        assert_eq!(error.current_asset(), Some(&current));
    }
    assert_eq!(bench.service.asset(&read.id).unwrap(), current);
    let unnamed = ProductCommand::ChangeAsset {
        id: read.id.clone(),
        change: AssetChange::Delete,
    };
    assert_eq!(
        refused_field(bench.execute(unnamed, None)),
        "expected_revision"
    );
}

#[test]
fn restoring_writes_the_old_content_as_a_new_version() {
    let bench = Bench::new();
    let mut asset = bench.asset("First");
    let first = asset.current.content.clone();
    for text in ["two", "three"] {
        asset = bench.change(&asset, edit(principle("Later", text)));
    }
    asset = bench.change(&asset, use_it(AssetUsage::Always));

    let restored = bench
        .try_change(&asset, AssetChange::Restore { version: 1 })
        .unwrap();

    assert_eq!(restored.events[0].action, "restored");
    let restored = restored.asset().unwrap().clone();
    assert_eq!(restored.current.number, 4);
    assert_eq!(restored.current.restored_from, Some(1));
    assert_eq!(restored.current.content, first);
    assert_eq!(restored.usage, AssetUsage::Always);
    let versions = bench.service.asset_versions(&asset.id, None, 10).unwrap();
    let found: Vec<_> = versions
        .items
        .iter()
        .map(|version| (version.number, version.content.title()))
        .collect();
    assert_eq!(
        found,
        [(4, "First"), (3, "Later"), (2, "Later"), (1, "First")]
    );

    // The current version already says this.
    for version in [1, 4] {
        let again = bench.try_change(&restored, AssetChange::Restore { version });
        assert!(again.unwrap().events.is_empty());
    }
    let missing = bench.try_change(&restored, AssetChange::Restore { version: 5 });
    assert!(matches!(
        missing.unwrap_err(),
        CommandError::Product(ProductError::NotFound { .. })
    ));
}

#[test]
fn versions_are_read_in_pages_and_compared() {
    let bench = Bench::new();
    let mut asset = bench.asset("A");
    for text in ["two", "three", "four", "five"] {
        asset = bench.change(&asset, edit(principle("A", text)));
    }
    let page = |before| {
        let page = bench.service.asset_versions(&asset.id, before, 2).unwrap();
        let numbers: Vec<_> = page.items.iter().map(|version| version.number).collect();
        (numbers, page.has_older)
    };
    assert_eq!(page(None), (vec![5, 4], true));
    assert_eq!(page(Some(4)), (vec![3, 2], true));
    assert_eq!(page(Some(2)), (vec![1], false));
    assert_eq!(page(Some(1)), (vec![], false));

    let second = bench.service.asset_version(&asset.id, 2).unwrap().unwrap();
    let mut changed = principle("A", "two");
    changed.counterexamples = "Not like this".into();
    let changed = AssetContent::DesignPrinciple(changed);
    let changes = asset_changes(&asset.current.content, &changed);
    let found: Vec<_> = changes
        .iter()
        .map(|change| (change.field, change.before.as_str(), change.after.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            (AssetField::Text, "five", "two"),
            (AssetField::Counterexamples, "", "Not like this"),
        ]
    );
    assert!(asset_changes(&second.content, &second.content).is_empty());
    assert_eq!(bench.service.asset_version(&asset.id, 6).unwrap(), None);
}

/// Changes the file of a store behind its back.
fn damaged(home: &std::path::Path, sql: &str) {
    let path = LiliaDataPaths::from_home(home).product_db();
    let conn = rusqlite::Connection::open(path).unwrap();
    assert!(conn.execute(sql, []).unwrap() > 0);
}

#[test]
fn what_cannot_be_read_hides_no_other_version_and_can_be_deleted() {
    let home = tempfile::tempdir().unwrap();
    let paths = LiliaDataPaths::from_home(home.path());
    let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
    let bench = Bench::on(Arc::new(SqliteProductStore::open(&writer).unwrap()));
    let mut asset = bench.asset("A");
    for text in ["two", "three", "four", "five"] {
        asset = bench.change(&asset, edit(principle("A", text)));
    }
    let other = bench.asset("B");
    let project = project_id("p-1");
    let service = &bench.service;
    assert!(service.unreadable_assets(&project).unwrap().is_empty());

    let break_versions = "UPDATE project_asset_versions SET content_json = '{}'
        WHERE number IN (2, 3, 4)";
    damaged(home.path(), break_versions);
    let page = service.asset_versions(&asset.id, None, 1).unwrap();
    assert_eq!((page.items[0].number, page.has_older), (5, true));
    let page = service.asset_versions(&asset.id, Some(5), 1).unwrap();
    assert_eq!((page.items[0].number, page.has_older), (1, false));

    damaged(
        home.path(),
        "UPDATE project_asset_versions SET content_json = '{}' WHERE number = 5",
    );
    assert_eq!(bench.titles("p-1"), ["B"]);
    let unreadable = service.unreadable_assets(&project).unwrap();
    assert_eq!(unreadable, [(asset.id.clone(), asset.revision)]);
    let mut old = asset.clone();
    old.revision = other.revision;
    bench.try_change(&old, AssetChange::Delete).unwrap_err();
    bench.try_change(&asset, AssetChange::Delete).unwrap();
    assert!(service.unreadable_assets(&project).unwrap().is_empty());
    assert_eq!(bench.titles("p-1"), ["B"]);
}

#[test]
fn a_title_is_one_line_without_hidden_characters() {
    let bench = Bench::new();
    let asset = bench.asset(" 一个\n入口\u{202e} ");
    assert_eq!(asset.title(), "一个 入口");
    bench
        .try_create("p-1", principle("\u{202e}", "text"))
        .unwrap_err();
}

#[test]
fn a_principle_keeps_to_the_limits() {
    let bench = Bench::new();
    let long = |count| "原".repeat(count);
    let title = refused_field(bench.try_create("p-1", principle(" ", "text")));
    assert_eq!(title, "title");
    let title = principle(&long(ASSET_TITLE_MAX_CHARS + 1), "text");
    assert_eq!(refused_field(bench.try_create("p-1", title)), "title");
    let empty = refused_field(bench.try_create("p-1", principle("A", "\n")));
    assert_eq!(empty, "text");

    let mut full = principle(&long(ASSET_TITLE_MAX_CHARS), &long(PRINCIPLE_MAX_CHARS - 1));
    full.examples = format!(" {} ", long(1));
    let asset = bench.try_create("p-1", full.clone()).unwrap();
    let asset = asset.asset().unwrap().clone();
    full.examples.push_str(&long(1));
    let changed = bench.try_change(&asset, edit(full));
    assert_eq!(refused_field(changed), "content");
    assert_eq!(bench.service.asset(&asset.id).unwrap(), asset);

    let mut archived = bench.store.get_project(&project_id("p-2")).unwrap();
    archived.archive = ProjectArchiveState::Archived;
    bench.store.upsert_project(&archived).unwrap();
    for project in ["p-2", "gone"] {
        assert!(bench.try_create(project, principle("A", "text")).is_err());
    }
}

#[test]
fn a_repeated_command_does_nothing_twice() {
    let bench = Bench::new();
    let create = ProductCommand::CreateAsset(NewAsset {
        project_id: project_id("p-1"),
        content: AssetContent::DesignPrinciple(principle("A", "text")),
        usage: AssetUsage::Always,
    });
    let run = |key: &str, command: &ProductCommand, expected| {
        bench.execute_as(Actor::User, key, command, expected)
    };
    let first = run("create", &create, None).unwrap();
    let asset = first.asset().unwrap().clone();
    let change = |change| ProductCommand::ChangeAsset {
        id: asset.id.clone(),
        change,
    };
    let edited = change(edit(principle("A", "newer")));
    let expected = Some(asset.revision.into());
    let second = run("edit", &edited, expected).unwrap();
    let revision = second.asset().unwrap().revision;
    let restore = change(AssetChange::Restore { version: 1 });
    let third = run("restore", &restore, Some(revision.into())).unwrap();

    for (key, command, expected, outcome) in [
        ("create", &create, None, &first),
        ("edit", &edited, expected, &second),
        ("restore", &restore, Some(revision.into()), &third),
    ] {
        let again = run(key, command, expected).unwrap();
        assert!(again.duplicate);
        assert_eq!(
            (&again.value, &again.events),
            (&outcome.value, &outcome.events)
        );
    }
    assert_eq!(bench.titles("p-1"), ["A"]);
    let versions = bench.service.asset_versions(&asset.id, None, 10).unwrap();
    assert_eq!(versions.items.len(), 3);
}

#[test]
fn assets_keep_the_order_the_user_gives_them() {
    let bench = Bench::new();
    let [a, b, c] = ["A", "B", "C"].map(|title| bench.asset(title));
    assert_eq!(bench.titles("p-1"), ["A", "B", "C"]);
    let c = bench.change(&c, after(Some(&a)));
    assert_eq!(bench.titles("p-1"), ["A", "C", "B"]);
    // Moving one is no change of the others.
    let b = bench.change(&b, after(None));
    assert_eq!(bench.titles("p-1"), ["B", "A", "C"]);
    assert!(bench.try_change(&b, after(None)).unwrap().events.is_empty());

    let other = bench.try_create("p-2", principle("D", "text")).unwrap();
    let wrong = after(Some(other.asset().unwrap()));
    assert_eq!(refused_field(bench.try_change(&c, wrong)), "after");
}

#[test]
fn a_task_names_principles_until_they_are_deleted() {
    let bench = Bench::new();
    let [a, b, off] = ["A", "B", "Off"].map(|title| bench.asset(title));
    let off = bench.change(&off, use_it(AssetUsage::Disabled));
    let other = bench.try_create("p-2", principle("D", "text")).unwrap();
    let other = other.asset().unwrap();
    let task = bench.task();

    assert_eq!(
        refused_field(bench.choose(&task, &[other])),
        "principle_ids"
    );
    assert!(bench.choose(&task, &[&off]).is_err());
    let mut gone = a.clone();
    gone.id = ProjectAssetId::new("gone").unwrap();
    assert!(bench.choose(&task, &[&gone]).is_err());
    assert_eq!(bench.service.task(&task.id).unwrap(), task);

    let chosen = bench.choose(&task, &[&b, &a, &b]).unwrap();
    assert_eq!(chosen.events[0].action, "principles_changed");
    let task = chosen.task().unwrap().clone();
    assert_eq!(task.principle_ids, [b.id.clone(), a.id.clone()]);

    // A choice from before stays when the principle is disabled.
    let b = bench.change(&b, use_it(AssetUsage::Disabled));
    let task = bench
        .choose(&task, &[&a, &b])
        .unwrap()
        .task()
        .unwrap()
        .clone();
    assert_eq!(task.principle_ids, [a.id.clone(), b.id.clone()]);

    let cursor = bench.service.cursor().unwrap();
    let deleted = bench.try_change(&a, AssetChange::Delete).unwrap();
    assert_eq!(
        deleted.value,
        CommandValue::Deleted {
            kind: ProductEntityKind::ProjectAsset,
            id: a.id.as_str().into(),
        }
    );
    let events = bench.service.events_after(cursor, 10).unwrap().items;
    assert_eq!(events, deleted.events);
    assert_eq!(
        actions(&events),
        [
            ("project_asset", a.id.as_str(), "deleted"),
            ("task", task.id.as_str(), "principles_changed"),
        ]
    );
    assert!(events[0].sequence < events[1].sequence);
    let kept = bench.service.task(&task.id).unwrap();
    assert_eq!(kept.principle_ids, [b.id]);
    assert_eq!(events[1].revision, Some(kept.revision.get()));
    assert!(kept.revision > task.revision);
    assert!(bench.service.asset(&a.id).is_err());
    let versions = bench.service.asset_versions(&a.id, None, 10).unwrap();
    assert!(versions.items.is_empty());
}

#[test]
fn a_deleted_project_leaves_its_assets_switched_off_in_the_default_workspace() {
    let bench = Bench::new();
    let default = bench.store.ensure_default_workspace_project(None).unwrap();
    let own = bench.try_create(default.id.as_str(), principle("Own", "text"));
    let own = own.unwrap().asset().unwrap().clone();
    let [a, b] = ["A", "B"].map(|title| bench.asset(title));
    let b = bench.change(&b, after(None));
    let b = bench.change(&b, use_it(AssetUsage::Always));
    let task = bench.choose(&bench.task(), &[&a]).unwrap();
    let task = task.task().unwrap().clone();

    bench.store.delete_project(&project_id("p-1")).unwrap();

    let moved = bench
        .service
        .assets_in_project(&default_workspace_project_id())
        .unwrap();
    assert_eq!(bench.titles(default.id.as_str()), ["Own", "B", "A"]);
    assert_eq!(moved[0], own);
    for (moved, before) in moved[1..].iter().zip([&b, &a]) {
        assert_eq!(moved.usage, AssetUsage::Disabled);
        assert_eq!(moved.current, before.current);
        assert!(moved.revision > before.revision);
    }
    let task = bench.service.task(&task.id).unwrap();
    assert_eq!(task.principle_ids, std::slice::from_ref(&a.id));
    // The user can go on with them there.
    let a = bench.change(&moved[2], use_it(AssetUsage::WithTask));
    bench.change(&a, after(None));
    assert_eq!(bench.titles(default.id.as_str()), ["A", "Own", "B"]);
}

#[test]
fn assets_survive_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let paths = LiliaDataPaths::from_home(home.path());
    let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
    let open = || Arc::new(SqliteProductStore::open(&writer).unwrap());
    let bench = Bench::on(open());
    let asset = bench.asset("A");
    let asset = bench.change(&asset, edit(principle("A", "newer")));
    let asset = bench.change(&asset, AssetChange::Restore { version: 1 });
    drop(bench);

    let bench = Bench::on(open());
    assert_eq!(bench.service.asset(&asset.id).unwrap(), asset);
    let versions = bench.service.asset_versions(&asset.id, None, 10).unwrap();
    assert_eq!(versions.items.len(), 3);
    bench.change(&asset, use_it(AssetUsage::Always));
}

fn node(id: &str, name: &str) -> DiagramNode {
    DiagramNode {
        id: id.into(),
        name: name.into(),
        ..Default::default()
    }
}

fn edge(from: &str, to: &str) -> DiagramEdge {
    DiagramEdge {
        from: from.into(),
        to: to.into(),
        note: String::new(),
    }
}

/// An interface that writes through an entry into a database.
fn diagram() -> Diagram {
    Diagram {
        title: "Writes".into(),
        nodes: vec![
            node("ui", "Interface"),
            node("in", "Entry"),
            node("db", "Data"),
        ],
        edges: vec![edge("ui", "in"), edge("in", "db")],
        commit: Some("5a393f8a".into()),
        ..Default::default()
    }
}

fn redraw(diagram: Diagram) -> AssetChange {
    AssetChange::Edit(AssetPatch {
        content: Some(AssetContent::Diagram(diagram)),
        usage: None,
    })
}

impl Bench {
    fn try_draw(&self, diagram: Diagram) -> CommandResult {
        let new = NewAsset {
            project_id: project_id("p-1"),
            content: AssetContent::Diagram(diagram),
            usage: AssetUsage::Disabled,
        };
        self.execute(ProductCommand::CreateAsset(new), None)
    }

    fn draw(&self, diagram: Diagram) -> ProjectAsset {
        self.try_draw(diagram).unwrap().asset().unwrap().clone()
    }
}

#[test]
fn a_diagram_keeps_the_commit_it_was_written_at() {
    let bench = Bench::new();
    let asset = bench.draw(diagram());
    let mut later = diagram();
    later.commit = Some("bf52470".into());
    let same = bench.try_change(&asset, redraw(later.clone())).unwrap();
    assert!(same.events.is_empty());

    later.nodes[1].note = "Checks the revision".into();
    let asset = bench.change(&asset, redraw(later.clone()));
    assert_eq!(asset.current.content, AssetContent::Diagram(later.clone()));
    let restored = bench.change(&asset, AssetChange::Restore { version: 1 });
    assert_eq!(restored.current.number, 3);
    assert_eq!(restored.current.content, AssetContent::Diagram(diagram()));

    later.commit = Some("--output=x".into());
    let asset = bench.change(&restored, redraw(later));
    let stored = asset.current.content.as_diagram().unwrap();
    assert_eq!(stored.commit, None);
}

#[test]
fn a_diagram_command_that_runs_again_after_a_commit_is_the_same_one() {
    let bench = Bench::new();
    let create = |commit: &str| {
        let mut content = diagram();
        content.commit = Some(commit.into());
        ProductCommand::CreateAsset(NewAsset {
            project_id: project_id("p-1"),
            content: AssetContent::Diagram(content),
            usage: AssetUsage::Disabled,
        })
    };
    let first = bench.execute_as(agent(), "k", &create("5a393f8"), None);
    let again = bench.execute_as(agent(), "k", &create("bf52470"), None);
    let again = again.unwrap();
    assert!(again.duplicate);
    assert_eq!(again.asset(), first.unwrap().asset());
}

#[test]
fn a_diagram_names_what_was_added_changed_and_removed() {
    let before = diagram();
    let mut after = diagram();
    after.nodes[1] = DiagramNode {
        path: "crates/product".into(),
        ..node("in", "Service")
    };
    after.nodes.remove(0);
    after.nodes.push(node("ai", "Agent"));
    after.edges = vec![
        DiagramEdge {
            note: "in one transaction".into(),
            ..edge("in", "db")
        },
        edge("ai", "in"),
    ];
    let content = AssetContent::Diagram;
    let changes = asset_changes(&content(before.clone()), &content(after));
    let found: Vec<_> = changes
        .iter()
        .map(|change| (change.field, change.before.as_str(), change.after.as_str()))
        .collect();
    use AssetField::{Edge, Node};
    assert_eq!(
        found,
        [
            (Node, "Interface", ""),
            (Node, "Entry", "Service · crates/product"),
            (Node, "", "Agent"),
            (Edge, "Interface → Entry", ""),
            (Edge, "Entry → Data", "Service → Data\nin one transaction"),
            (Edge, "", "Agent → Service"),
        ]
    );
    let mut renamed = before.clone();
    renamed.nodes[1].name = "Service".into();
    let changes = asset_changes(&content(before), &content(renamed));
    assert_eq!(changes.len(), 1, "its edges are still the same");
}

#[test]
fn a_diagram_that_makes_no_sense_or_is_too_large_is_refused() {
    let bench = Bench::new();
    let refused = |change: &dyn Fn(&mut Diagram)| {
        let mut wrong = diagram();
        change(&mut wrong);
        refused_field(bench.try_draw(wrong))
    };
    assert_eq!(refused(&|one| one.title = " ".into()), "title");
    assert_eq!(
        refused(&|one| one.nodes[0].name = "\u{202e}".into()),
        "nodes"
    );
    assert_eq!(refused(&|one| one.nodes[0].name = " Entry".into()), "nodes");
    assert_eq!(refused(&|one| one.nodes[0].id = "in".into()), "nodes");
    assert_eq!(refused(&|one| one.edges[0].to = "gone".into()), "edges");
    assert_eq!(refused(&|one| one.edges.push(edge("ui", "in"))), "edges");
    assert_eq!(
        refused(&|one| one.note = "x".repeat(DIAGRAM_MAX_CHARS)),
        "content"
    );
    assert_eq!(refused(&|one| *one = Diagram::default()), "title");
    assert_eq!(refused(&|one| one.nodes.clear()), "nodes");
    let mut full = Diagram {
        title: "Full".into(),
        nodes: (0..DIAGRAM_MAX_NODES)
            .map(|at| node(&at.to_string(), &format!("n{at}")))
            .collect(),
        ..Default::default()
    };
    // There and back, and to itself.
    full.edges = (0..DIAGRAM_MAX_EDGES)
        .map(|at| (at / DIAGRAM_MAX_NODES, at % DIAGRAM_MAX_NODES))
        .map(|(from, to)| edge(&from.to_string(), &to.to_string()))
        .collect();
    bench.draw(full.clone());
    full.edges.push(edge("5", "5"));
    assert_eq!(refused_field(bench.try_draw(full.clone())), "edges");
    full.nodes.push(node("one more", "one more"));
    assert_eq!(refused_field(bench.try_draw(full)), "nodes");
}

#[test]
fn a_diagram_is_no_principle() {
    let bench = Bench::new();
    let drawn = bench.draw(diagram());
    let written = bench.asset("A");
    for (asset, change, field) in [
        (&drawn, use_it(AssetUsage::Always), "usage"),
        (&drawn, edit(principle("A", "text")), "content"),
        (&written, redraw(diagram()), "content"),
    ] {
        assert_eq!(refused_field(bench.try_change(asset, change)), field);
    }
    let chosen = bench.choose(&bench.task(), &[&drawn]);
    assert_eq!(refused_field(chosen), "principle_ids");
}

/// A program from before diagrams meets them as content of a kind it does not know.
#[test]
fn an_asset_of_an_unknown_kind_is_left_alone() {
    let home = tempfile::tempdir().unwrap();
    let paths = LiliaDataPaths::from_home(home.path());
    let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
    let bench = Bench::on(Arc::new(SqliteProductStore::open(&writer).unwrap()));
    let [first, unknown, last] = ["A", "B", "C"].map(|title| bench.asset(title));
    let stored = || {
        let path = LiliaDataPaths::from_home(home.path()).product_db();
        let conn = rusqlite::Connection::open(path).unwrap();
        let read = "SELECT content_json FROM project_asset_versions WHERE asset_id = ?1";
        conn.query_row(read, [unknown.id.as_str()], |row| row.get::<_, String>(0))
            .unwrap()
    };
    let kind = r#"{"kind":"map","value":{"places":[]}}"#;
    let path = LiliaDataPaths::from_home(home.path()).product_db();
    rusqlite::Connection::open(path)
        .unwrap()
        .execute(
            "UPDATE project_asset_versions SET content_json = ?1 WHERE asset_id = ?2",
            [kind, unknown.id.as_str()],
        )
        .unwrap();
    assert_eq!(bench.titles("p-1"), ["A", "C"]);
    assert_eq!(
        bench
            .service
            .assets_in_project(&project_id("p-1"))
            .unwrap()
            .len(),
        2
    );
    bench.change(&last, after(None));
    bench.change(&first, edit(principle("A", "newer")));
    let task = bench.choose(&bench.task(), &[&first]).unwrap();
    assert_eq!(task.task().unwrap().principle_ids, [first.id]);
    bench
        .try_change(&unknown, use_it(AssetUsage::Always))
        .unwrap_err();
    bench.store.delete_project(&project_id("p-1")).unwrap();
    assert_eq!(stored(), kind);
}
