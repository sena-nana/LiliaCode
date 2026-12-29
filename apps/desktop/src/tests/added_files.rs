use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lilia_harness::{LiliaPermissionMode, ReasoningEffort};
use nana_ui::runtime::view::StorePath;
use nana_ui_platform::{FileDragInput, FileDragKind, InputModifiers, InputPayload, WindowId};

use super::desk::{Desk, open_app, repository};
use super::found_messages::Running;
use super::support::{ScriptedAdapter, text};
use crate::composer::{Dropped, add_files, file_mentions, sort_dropped};
use crate::messages::{ComposerTarget, ConversationMsg, DesktopMessage, ShellMsg, WorkplaceMsg};
use crate::store::{
    ComposerStore, ComposerStoreStoreFields, ConversationStoreStoreFields, FileDrag,
    ShellStoreStoreFields, WorkbenchStoreStoreFields, WorkspaceFileEntryRow,
};
use crate::target_ids;

const MAIN: WindowId = WindowId::PRIMARY;

/// A file of one byte more than an attachment may have.
fn too_large(path: PathBuf) -> PathBuf {
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(20 * 1024 * 1024 + 1).unwrap();
    path
}

fn drag(running: &mut Running, kind: FileDragKind, paths: &[PathBuf]) {
    hold(running, MAIN, kind, paths);
}

fn hold(running: &mut Running, window: WindowId, kind: FileDragKind, paths: &[PathBuf]) {
    let zone = running.node(window, target_ids::CHAT_DROP_ZONE).unwrap();
    let bounds = running.host.with_document(window, |document| {
        let world = document.context().world();
        world.node_viewport_bounds(zone).unwrap()
    });
    let at = bounds.unwrap().unwrap();
    let input = InputPayload::FileDrag(FileDragInput {
        kind,
        paths: paths.to_vec(),
        position: Some((at.x + at.width / 2.0, at.y + at.height / 2.0)),
        modifiers: InputModifiers::default(),
    });
    running.host.input(window, input, None).unwrap();
    running.turn();
}

fn active(running: &Running) -> String {
    let shell = running.store(MAIN).shell();
    shell.active_conversation_id().get_untracked()
}

fn composer(running: &Running) -> ComposerStore {
    let conversation = running.store(MAIN).conversation();
    conversation.composer().get_untracked()
}

#[test]
fn dropped_files_go_where_they_are_of_use() {
    let (home, root) = (tempfile::tempdir().unwrap(), repository());
    let outside = tempfile::tempdir().unwrap();
    let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
    let app = open_app(home.path(), root.path(), &adapter, |_| {});
    let picture = root.path().join("logo.png");
    super::write_sample_png(&picture, 1, 1, &[255; 4]);
    let notes = outside.path().join("notes.txt");
    std::fs::write(&notes, "outside\n").unwrap();
    let folder = outside.path().join("other");
    std::fs::create_dir(&folder).unwrap();
    let large = too_large(outside.path().join("large.bin"));
    let mut running = Running::with(app, vec![home, root]);
    let shell = running.store(MAIN).shell();
    running.turn_for(std::time::Duration::from_millis(500));

    let files = [
        std::fs::canonicalize(picture.with_file_name("src/a.rs")).unwrap(),
        picture,
        notes,
        large,
    ];
    drag(&mut running, FileDragKind::Hover, &files);
    let announced = |files, folders| Some(FileDrag { files, folders });
    running.turn_until("the files are announced", |running| {
        composer(running).file_drag == announced(Some(4), 0)
    });
    drag(&mut running, FileDragKind::Drop, &files);
    running.turn_until("the files are added", |running| {
        !composer(running).refused_files.is_empty()
    });
    let shown = composer(&running);
    assert_eq!(shown.file_drag, None);
    assert_eq!(shown.draft_prompt.trim(), "@src/a.rs");
    let attached: Vec<_> = shown.composer_attachments.iter().collect();
    let names: Vec<_> = attached.iter().map(|row| row.filename.as_str()).collect();
    assert_eq!(names, ["logo.png", "notes.txt"]);
    let refused = &shown.refused_files[&active(&running)];
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].name, "large.bin");

    let project = shell.active_project_id().get_untracked();
    let folder = [folder];
    drag(&mut running, FileDragKind::Hover, &folder);
    running.turn_until("the folder is announced", |running| {
        composer(running).file_drag == announced(Some(0), 1)
    });
    drag(&mut running, FileDragKind::Drop, &folder);
    running.turn_until("the folder is opened", |_| {
        shell.active_project_id().get_untracked() != project
    });
    let attached = composer(&running).composer_attachments;
    assert!(attached.iter().all(|row| row.filename != "other"));
}

#[test]
fn only_a_copy_is_limited_in_size() {
    let (home, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let inside = too_large(root.path().join("large.log"));
    let missing = root.path().join("missing.txt");
    let paths = [inside, missing, root.path().to_path_buf()];
    let added = add_files(home.path(), Some(root.path()), &paths);
    assert_eq!(added.mentions, ["large.log"]);
    assert_eq!(added.refused.len(), 2);
    assert_ne!(added.refused[0].reason, added.refused[1].reason);

    // A path that the message could not name is sent as a copy instead.
    for name in ["old (1)", "'quoted'.txt", "end,"] {
        let odd = root.path().join(name);
        std::fs::write(&odd, "a\n").unwrap();
        let added = add_files(home.path(), Some(root.path()), &[odd]);
        let taken = (added.mentions.len(), added.attachments.len());
        // With a space it is quoted, and read as it stands.
        let expected = if name.contains(' ') { (1, 0) } else { (0, 1) };
        assert_eq!(taken, expected, "{name}");
    }

    // Without a project there is nothing to refer to.
    let small = root.path().join("small.txt");
    std::fs::write(&small, "a\n").unwrap();
    let added = add_files(home.path(), None, &[small]);
    assert!(added.mentions.is_empty() && added.refused.is_empty());
    assert_eq!(added.attachments.len(), 1);
}

#[test]
fn files_reach_the_conversation_they_were_meant_for() {
    let (home, root) = (tempfile::tempdir().unwrap(), repository());
    let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
    let mut desk = Desk::open(home.path(), root.path(), &adapter);
    let first = desk.conversation(&adapter, "first", &[]);
    let second = desk.conversation(&adapter, "second", &[]);
    let outside = tempfile::tempdir().unwrap();
    let notes = outside.path().join("notes.txt");
    std::fs::write(&notes, "outside\n").unwrap();
    let paths = [root.path().join("src/a.rs"), notes];
    let added = add_files(home.path(), Some(root.path()), &paths);
    desk.send(ConversationMsg::FilesAdded {
        conversation: first.clone(),
        page: 0,
        added: Box::new(added),
    });
    let composer = desk.store().conversation().composer();
    let shown = || {
        let composer = composer.get_untracked();
        (composer.draft_prompt, composer.composer_attachments.len())
    };
    assert_eq!(desk.active(), second);
    assert_eq!(shown(), (String::new(), 0));
    desk.show(&first);
    assert_eq!(shown(), ("@src/a.rs ".to_owned(), 1));
}

#[cfg(unix)]
#[test]
fn a_pipe_does_not_hold_up_the_other_files() {
    let (home, root) = (tempfile::tempdir().unwrap(), repository());
    let pipe = root.path().join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    let backslash = root.path().join("a\\b.txt");
    std::fs::write(&backslash, "a\n").unwrap();
    let paths = [pipe, backslash, root.path().join("src/a.rs")];
    let added = add_files(home.path(), Some(root.path()), &paths);
    assert_eq!(added.refused.len(), 1);
    assert_eq!(added.attachments.len(), 1);
    assert_eq!(added.mentions, ["src/a.rs"]);
}

#[test]
fn files_for_a_new_conversation_stay_with_it() {
    let (home, root) = (tempfile::tempdir().unwrap(), repository());
    let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
    let app = open_app(home.path(), root.path(), &adapter, |_| {});
    let (other, unused) = {
        let harness = app.harness_arc();
        let harness = harness.read().unwrap();
        let project = harness.list_projects().unwrap()[0].id.clone();
        let made = harness.create_conversation(Some(&project), "other");
        let unused = harness.create_project("unused", None).unwrap();
        let other = made.unwrap().id.as_str().to_owned();
        (other, unused.id.as_str().to_owned())
    };
    // A project without conversations shows the page of a new one.
    let open_new = |running: &mut Running| {
        running.send(MAIN, ShellMsg::SelectProject(unused.clone()));
        running.turn_until("a new conversation is shown", |running| {
            active(running).is_empty()
        });
    };
    let missing = root.path().join("missing.txt");
    let paths = [root.path().join("src/a.rs"), missing];
    let read = add_files(home.path(), Some(root.path()), &paths);
    let arrive = |running: &mut Running, conversation: &str, page| {
        let added = Box::new(read.clone());
        let conversation = conversation.to_owned();
        running.send(
            MAIN,
            ConversationMsg::FilesAdded {
                conversation,
                page,
                added,
            },
        );
    };
    let mut running = Running::with(app, vec![home, root]);
    open_new(&mut running);

    // The user opened another conversation while the files were being read.
    running.select(&other);
    arrive(&mut running, &other, 0);
    arrive(&mut running, "", 0);
    let shown = composer(&running);
    assert_eq!(shown.draft_prompt, "@src/a.rs ");
    assert_eq!(shown.refused_files[&other].len(), 1, "its own note stays");
    open_new(&mut running);
    assert_eq!(composer(&running).draft_prompt, "@src/a.rs ");

    // The new conversation was begun meanwhile.
    running.send(MAIN, ConversationMsg::TogglePlanMode);
    running.turn();
    let begun = active(&running);
    assert!(!begun.is_empty() && begun != other);
    arrive(&mut running, "", 0);
    assert_eq!(composer(&running).draft_prompt, "@src/a.rs @src/a.rs ");
    assert_eq!(composer(&running).refused_files[&begun].len(), 1);

    // Another page of a new one has begun since; the slow file still knows its own.
    let project = running.store(MAIN).shell().active_project_id();
    let harness = running.host.program().state.inner.harness_arc();
    let next = harness
        .read()
        .unwrap()
        .create_project("next", None)
        .unwrap();
    let next = next.id.as_str().to_owned();
    running.send(MAIN, ShellMsg::SelectProject(next.clone()));
    running.turn_until("the next project is shown", |_| {
        project.get_untracked() == next
    });
    running.send(MAIN, ConversationMsg::TogglePlanMode);
    running.turn();
    let last = active(&running);
    arrive(&mut running, "", 0);
    assert_eq!(composer(&running).draft_prompt, "");

    // It is open in another window by now, which shows it.
    running.select(&begun);
    assert!(composer(&running).draft_prompt.ends_with("@src/a.rs "));
    let window = running.open_window(&other);
    running.select(&last);
    let shown = |running: &Running| {
        let conversation = running.store(window).conversation();
        conversation.composer().draft_prompt().get_untracked()
    };
    let before = shown(&running);
    arrive(&mut running, &other, 0);
    running.turn_until("the other window shows it", |running| {
        shown(running) == format!("{before}@src/a.rs ")
    });
}

#[test]
fn a_drive_that_never_answers_does_not_hold_up_the_rest() {
    let is_dir: fn(&Path) -> bool = |path| {
        if path.starts_with("/gone") {
            std::thread::sleep(Duration::from_secs(3600));
        }
        path.is_dir()
    };
    let (home, root) = (tempfile::tempdir().unwrap(), repository());
    let (file, folder) = (root.path().join("src/a.rs"), root.path().join("src"));
    let gone = PathBuf::from("/gone/b.txt");
    let paths = vec![gone.clone(), file.clone(), folder.clone()];
    let mut dropped = sort_dropped(paths, Duration::from_secs(2), is_dir);
    assert_eq!(dropped.files, [file]);
    assert_eq!(dropped.folders, [folder]);
    assert_eq!(dropped.silent, [gone]);

    dropped.folders.clear();
    let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
    let mut desk = Desk::open(home.path(), root.path(), &adapter);
    let target = ComposerTarget {
        conversation: String::new(),
        page: 0,
        workspace: Some(root.path().to_owned()),
    };
    let drop_on = |desk: &mut Desk, dropped: &Dropped| {
        desk.send(ConversationMsg::FilesDropped {
            composer: Some(target.clone()),
            dropped: dropped.clone(),
        });
        desk.store().conversation().composer().get_untracked()
    };
    let shown = drop_on(&mut desk, &dropped);
    assert_eq!(shown.draft_prompt, "@src/a.rs ");
    assert_eq!(shown.refused_files[""][0].name, "b.txt");

    // The page of a folder dropped along shows the same draft, in another project.
    let other = tempfile::tempdir().unwrap();
    dropped.folders.push(other.path().to_owned());
    let shown = drop_on(&mut desk, &dropped);
    assert_eq!(shown.draft_prompt, "@src/a.rs ");
    assert_eq!(shown.composer_attachments.len(), 1);
}

#[test]
fn only_a_few_paths_are_looked_at_at_once() {
    static NOW: AtomicUsize = AtomicUsize::new(0);
    static MOST: AtomicUsize = AtomicUsize::new(0);
    let is_dir: fn(&Path) -> bool = |path| {
        let now = NOW.fetch_add(1, Ordering::SeqCst) + 1;
        MOST.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(5));
        NOW.fetch_sub(1, Ordering::SeqCst);
        path.ends_with("0")
    };
    let paths: Vec<_> = (0..200).map(|n| PathBuf::from(n.to_string())).collect();
    let dropped = sort_dropped(paths.clone(), Duration::from_secs(60), is_dir);
    assert_eq!(dropped.files, paths[1..]);
    assert_eq!(dropped.folders, paths[..1]);
    assert!((2..=16).contains(&MOST.load(Ordering::SeqCst)));

    let start = Instant::now();
    let nothing = sort_dropped(Vec::new(), Duration::from_secs(60), is_dir);
    assert_eq!(nothing, Dropped::default());
    assert!(start.elapsed() < Duration::from_secs(30));
}

#[test]
fn slow_files_do_not_reach_another_project() {
    let (home, root) = (tempfile::tempdir().unwrap(), repository());
    let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
    let app = open_app(home.path(), root.path(), &adapter, |_| {});
    let [first, next] = ["first", "next"].map(|name| {
        let harness = app.harness_arc();
        let made = harness.read().unwrap().create_project(name, None);
        made.unwrap().id.as_str().to_owned()
    });
    let outside = tempfile::tempdir().unwrap();
    let notes = outside.path().join("notes.txt");
    std::fs::write(&notes, "outside\n").unwrap();
    let paths = [root.path().join("src/a.rs"), notes];
    let added = add_files(home.path(), Some(root.path()), &paths);
    let mut running = Running::with(app, vec![home, root]);
    let shell = running.store(MAIN).shell();
    let show = |running: &mut Running, project: &str| {
        running.send(MAIN, ShellMsg::SelectProject(project.to_owned()));
        running.turn_until("the page of the project is shown", |running| {
            shell.active_project_id().get_untracked() == project && active(running).is_empty()
        });
    };
    let arrive = |running: &mut Running| {
        let message = ConversationMsg::FilesAdded {
            conversation: String::new(),
            page: 0,
            added: Box::new(added.clone()),
        };
        running.send(MAIN, message);
    };
    show(&mut running, &first);
    // Files make it the first of the pages.
    let missing = vec![PathBuf::from("/missing.txt")];
    running.send(MAIN, ConversationMsg::AttachComposerFiles(missing));
    running.turn_until("the page has its files", |running| {
        !composer(running).refused_files.is_empty()
    });
    show(&mut running, &next);

    // Its page shows the same draft, but a path would name a file of its own.
    arrive(&mut running);
    let shown = composer(&running);
    assert_eq!(shown.draft_prompt, "");
    assert_eq!(shown.composer_attachments.len(), 1);
    assert_eq!(shown.refused_files[""][0].name, "a.rs");

    running.send(MAIN, ConversationMsg::TogglePlanMode);
    let begun = active(&running);
    assert!(!begun.is_empty());
    let before = composer(&running);
    arrive(&mut running);
    assert_eq!(composer(&running), before);

    show(&mut running, &first);
    assert_eq!(composer(&running).draft_prompt, "@src/a.rs ");
}

#[test]
fn files_of_a_page_that_was_left_stay_out_of_other_windows() {
    let (home, root) = (tempfile::tempdir().unwrap(), repository());
    let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
    let app = open_app(home.path(), root.path(), &adapter, |_| {});
    let (used, empty) = {
        let harness = app.harness_arc();
        let harness = harness.read().unwrap();
        let project = harness.list_projects().unwrap()[0].id.clone();
        let used = harness.create_conversation(Some(&project), "used").unwrap();
        let empty = harness.create_project("empty", None).unwrap();
        (used.id.as_str().to_owned(), empty.id.as_str().to_owned())
    };
    let paths = [root.path().join("src/a.rs")];
    let added = add_files(home.path(), Some(root.path()), &paths);
    let mut running = Running::with(app, vec![home, root]);
    running.select(&used);
    let other = running.open_window(&used);
    running.send(other, ShellMsg::SelectProject(empty.clone()));
    running.turn_until("the page of a new conversation is shown", |running| {
        let shell = running.store(other).shell();
        shell.active_conversation_id().get_untracked().is_empty()
    });
    let message = ConversationMsg::FilesAdded {
        conversation: String::new(),
        page: 0,
        added: Box::new(added),
    };
    running.send(MAIN, message);
    running.turn_for(Duration::from_millis(200));
    let shown = running.store(other).conversation().composer();
    assert_eq!(shown.draft_prompt().get_untracked(), "");
    running.send(MAIN, ShellMsg::SelectProject(empty));
    running.turn_until("the files are on the page they were for", |running| {
        composer(running).draft_prompt == "@src/a.rs "
    });
}

#[test]
fn a_late_count_does_not_announce_files_that_went_to_another_window() {
    let (home, root) = (tempfile::tempdir().unwrap(), repository());
    let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
    let app = open_app(home.path(), root.path(), &adapter, |_| {});
    let conversation = {
        let harness = app.harness_arc();
        let harness = harness.read().unwrap();
        let project = harness.list_projects().unwrap()[0].id.clone();
        let made = harness.create_conversation(Some(&project), "one").unwrap();
        made.id.as_str().to_owned()
    };
    let paths = [root.path().join("src")];
    let mut running = Running::with(app, vec![home, root]);
    let other = running.open_window(&conversation);
    let drag = |running: &Running, window| {
        let conversation = running.store(window).conversation();
        conversation.composer().file_drag().get_untracked()
    };
    hold(&mut running, other, FileDragKind::Hover, &paths);
    // The other window hears of the end after this one of the start.
    hold(&mut running, MAIN, FileDragKind::Hover, &paths);
    hold(&mut running, other, FileDragKind::Cancel, &paths);
    let late = ConversationMsg::DraggedFoldersCounted {
        paths: paths.to_vec(),
        folders: 1,
    };
    running.send(other, late);
    running.turn_until("the folder is announced", |running| {
        drag(running, MAIN).is_some()
    });
    assert_eq!(drag(&running, other), None);
}

#[test]
fn a_new_conversation_takes_over_what_was_prepared_for_it() {
    type Begin = fn(&str) -> DesktopMessage;
    let begin: [(Begin, bool); 3] = [
        (|_| ConversationMsg::TogglePlanMode.into(), true),
        (
            |project| ShellMsg::NewConversationInProject(project.to_owned()).into(),
            false,
        ),
        (|_| WorkplaceMsg::Choose { worktree: false }.into(), false),
    ];
    for (begin, is_plan) in begin {
        let (home, root) = (tempfile::tempdir().unwrap(), repository());
        let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
        let mut desk = Desk::open(home.path(), root.path(), &adapter);
        let harness = desk.app.harness_arc();
        let unused = {
            let harness = harness.read().unwrap();
            let mut project = harness.list_projects().unwrap().remove(0);
            for (key, value) in [
                ("default_permission_mode", "bypass"),
                ("default_reasoning_effort", "high"),
                ("default_plan_mode", "true"),
            ] {
                project.settings.values.insert(key.into(), value.into());
            }
            project.revision = project.revision.next();
            harness.product_store().upsert_project(&project).unwrap();
            harness.create_project("unused", None).unwrap().id
        };
        let project = desk.store().shell().active_project_id().get_untracked();
        desk.send(ShellMsg::SelectProject(project.clone()));
        assert_eq!(desk.active(), "");

        let outside = tempfile::tempdir().unwrap();
        let notes = outside.path().join("notes.txt");
        std::fs::write(&notes, "outside\n").unwrap();
        let paths = [root.path().join("src/a.rs"), notes];
        desk.send(ConversationMsg::FilesAdded {
            conversation: String::new(),
            page: 0,
            added: Box::new(add_files(home.path(), Some(root.path()), &paths)),
        });
        desk.send(ConversationMsg::DraftPromptChanged("看 @src/a.rs ".into()));
        desk.send(ConversationMsg::SetConversationPermissionMode(
            "read_only".into(),
        ));
        desk.send(ConversationMsg::SetConversationReasoningEffort(
            "low".into(),
        ));
        let prepared = |desk: &Desk| {
            let composer = desk.store().conversation().composer().get_untracked();
            (composer.draft_prompt, composer.composer_attachments)
        };
        let before = prepared(&desk);
        assert_eq!(before.1.len(), 1);

        desk.send(begin(&project));
        let begun = desk.active();
        assert!(!begun.is_empty());
        assert_eq!(prepared(&desk), before);
        let id = lilia_harness::ConversationId::new(&begun).unwrap();
        {
            let harness = harness.read().unwrap();
            let permission = harness.conversation_lilia_permission_mode(&id);
            assert_eq!(permission, LiliaPermissionMode::ReadOnly);
            let effort = harness.conversation_reasoning_effort(&id);
            assert_eq!(effort, ReasoningEffort::Low);
            assert_eq!(harness.is_conversation_plan_mode(&id), is_plan);
        }

        // It is in that conversation, and no longer in the next new one.
        let cx = desk.document.context_mut();
        desk.app.select_project(MAIN, cx, unused.as_str()).unwrap();
        assert_eq!(desk.active(), "");
        assert_eq!(prepared(&desk), (String::new(), Vec::new()));
        let cx = desk.document.context_mut();
        desk.app.select_conversation(MAIN, cx, &begun).unwrap();
        assert_eq!(prepared(&desk), before);
    }
}

#[test]
fn a_skill_that_begins_the_conversation_leaves_the_draft_in_it() {
    let (home, root) = (tempfile::tempdir().unwrap(), repository());
    let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
    let app = open_app(home.path(), root.path(), &adapter, |_| {});
    let mut running = Running::with(app, vec![home, root]);
    assert_eq!(active(&running), "");
    running.send(MAIN, ConversationMsg::DraftPromptChanged("还没写完".into()));
    running.send(
        MAIN,
        ConversationMsg::SkillPromptLoaded {
            skill_name: "review".into(),
            prompt: "检查写入顺序".into(),
        },
    );
    running.turn_until("the conversation begins", |running| {
        !active(running).is_empty()
    });
    assert_eq!(composer(&running).draft_prompt, "还没写完");
}

#[test]
fn only_files_of_the_project_count_as_mentioned() {
    let file = |path: &str, is_dir| WorkspaceFileEntryRow {
        path: path.to_owned(),
        name: path.to_owned(),
        parent_path: String::new(),
        is_dir,
        depth: 0,
    };
    let files = [
        file("src/a.rs", false),
        file("two words.md", false),
        file("src", true),
    ];
    let draft = r#"看 (@src/a.rs), a@src/a.rs @src @"two words.md" @none"#;
    let found: Vec<_> = file_mentions(draft, &files)
        .into_iter()
        .map(|range| &draft[range])
        .collect();
    assert_eq!(found, ["@src/a.rs", r#"@"two words.md""#]);
}
