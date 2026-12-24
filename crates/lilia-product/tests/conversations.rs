use std::sync::Arc;

use lilia_contracts::{
    Actor, ConversationId, ExpectedRevision, IdempotencyKey, ProductCommandMeta,
    ProductConversation, ProductEntity, ProductError, ProductEventSequence, Project, ProjectId,
};
use lilia_product::{
    CommandError, CommandResult, ConversationChange, LABEL_MAX_CHARS, ProductCommand,
    ProductService,
};
use lilia_storage::{HomeWriter, LiliaDataPaths, SqliteProductStore, WriterRole};

fn conversation(store: &SqliteProductStore, id: &str) -> ProductConversation {
    let project = ProjectId::new("p-1").unwrap();
    store
        .upsert_project(&Project::new(project.clone(), "p-1").unwrap())
        .unwrap();
    let id = ConversationId::new(id).unwrap();
    store
        .create_conversation(ProductConversation::new(id, project, "会话").unwrap())
        .unwrap()
}

fn label(service: &ProductService, seen: &ProductConversation, labels: &[&str]) -> CommandResult {
    let key = uuid::Uuid::new_v4().to_string();
    let mut meta =
        ProductCommandMeta::create(key.clone(), IdempotencyKey::new(key).unwrap()).unwrap();
    meta.actor = Some(Actor::User);
    meta.expected_revision = Some(ExpectedRevision::from(seen.revision));
    let labels = labels.iter().map(|label| (*label).to_owned()).collect();
    service.execute(
        &meta,
        &ProductCommand::ChangeConversation {
            id: seen.id.clone(),
            change: ConversationChange::SetLabels(labels),
        },
    )
}

fn labeled(
    service: &ProductService,
    seen: &ProductConversation,
    labels: &[&str],
) -> ProductConversation {
    let outcome = label(service, seen, labels).unwrap();
    outcome.conversation().unwrap().clone()
}

#[test]
fn labels_are_cleaned_and_shared_whatever_their_case() {
    let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
    let (one, other) = (conversation(&store, "c-1"), conversation(&store, "c-2"));
    let service = ProductService::new(store);

    let one = labeled(
        &service,
        &one,
        &["  存储\u{200b} ", "Rust", "\u{202e}", "rust"],
    );
    assert_eq!(one.labels, ["存储", "Rust"]);
    let other = labeled(&service, &other, &["RUST", "调研"]);
    assert_eq!(other.labels, ["Rust", "调研"]);

    // A label nobody has any more is free to be spelled anew.
    labeled(&service, &one, &["存储"]);
    let other = labeled(&service, &other, &[]);
    assert_eq!(labeled(&service, &other, &["RUST"]).labels, ["RUST"]);

    let longest = "长".repeat(LABEL_MAX_CHARS);
    let one = service.conversation(&one.id).unwrap();
    let one = labeled(&service, &one, &[&longest]);
    let refused = label(&service, &one, &[&longest, &format!("{longest}长")]);
    assert!(matches!(
        refused,
        Err(CommandError::Product(ProductError::InvalidInput { .. }))
    ));
    assert_eq!(service.conversation(&one.id).unwrap(), one);
}

#[test]
fn a_label_change_needs_the_current_revision_and_leaves_one_event() {
    let store = Arc::new(SqliteProductStore::open_in_memory().unwrap());
    let seen = conversation(&store, "c-1");
    let service = ProductService::new(Arc::clone(&store));
    let changed = labeled(&service, &seen, &["存储"]);
    assert_eq!(changed.revision, seen.revision.next());
    assert_eq!(changed.updated_at, seen.updated_at);
    assert!(
        label(&service, &changed, &["存储"])
            .unwrap()
            .events
            .is_empty()
    );
    let events = service
        .events_after(ProductEventSequence::ORIGIN, 10)
        .unwrap();
    let [event] = &events.items[..] else {
        panic!("{:?}", events.items);
    };
    assert_eq!(event.entity_id, "c-1");
    assert_eq!(event.revision, Some(changed.revision.get()));

    let Err(CommandError::Stale { current }) = label(&service, &seen, &["调研"]) else {
        panic!("a stale change went through");
    };
    assert_eq!(*current, ProductEntity::Conversation(changed.clone()));

    let archived = store.set_conversation_archived(&seen.id, true).unwrap();
    assert_eq!(archived.labels, ["存储"]);
    let restored = store.set_conversation_archived(&seen.id, false).unwrap();
    assert_eq!(restored.labels, ["存储"]);
}

#[test]
fn labels_survive_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let open = || {
        let paths = LiliaDataPaths::from_home(home.path());
        let writer = HomeWriter::acquire(&paths, WriterRole::Desktop).unwrap();
        Arc::new(SqliteProductStore::open(&writer).unwrap())
    };
    let id = {
        let store = open();
        let seen = conversation(&store, "c-1");
        labeled(&ProductService::new(store), &seen, &["存储", "待跟进"]).id
    };
    let service = ProductService::new(open());
    let restored = service.conversation(&id).unwrap();
    assert_eq!(restored.labels, ["存储", "待跟进"]);
}
