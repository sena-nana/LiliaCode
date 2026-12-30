use std::time::Duration;

use nana_ui::runtime::view::StorePath;
use nana_ui::settings::AppearanceEvent;
use nana_ui_platform::{InputModifiers, InputPayload, PointerId, WheelInput, WheelUnit, WindowId};

use super::desk::{open_app, repository};
use super::found_messages::Running;
use super::support::{ScriptedAdapter, text};
use crate::messages::ShellMsg;
use crate::store::{
    ConversationStoreStoreFields, LiveConversationStreamState, LiveStreamStoreStoreFields,
    MessageTextSize, ShellStoreStoreFields, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids;

const MAIN: WindowId = WindowId::PRIMARY;
const TURNS: usize = 40;

/// Two windows with the same long conversation.
struct Reading {
    running: Running,
    other: WindowId,
    conversation: String,
}

impl Reading {
    fn open() -> Self {
        let (home, root) = (tempfile::tempdir().unwrap(), repository());
        let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
        let app = open_app(home.path(), root.path(), &adapter, |_| {});
        let conversation = {
            let harness = app.harness_arc();
            let harness = harness.read().unwrap();
            let project = harness.list_projects().unwrap()[0].id.clone();
            let made = harness.create_conversation(Some(&project), "long").unwrap();
            for turn in 0..TURNS {
                let lines = "- 写入顺序由版本号决定，读取方不再等待。\n".repeat(turn % 7 + 1);
                let reply = format!("mark-{turn:02}\n\n{lines}\n```rust\nlet a = {turn};\n```\n");
                adapter.set_script(move |_| text(&reply));
                harness
                    .run_conversation_prompt(&made.id, "继续检查")
                    .unwrap();
            }
            made.id.as_str().to_owned()
        };
        let mut running = Running::with(app, vec![home, root]);
        running.select(&conversation);
        let other = running.open_window(&conversation);
        let mut reading = Self {
            running,
            other,
            conversation,
        };
        reading.settle();
        reading
    }

    fn settle(&mut self) {
        self.running.turn_for(Duration::from_millis(400));
    }

    fn choose(&mut self, size: MessageTextSize) {
        self.running.send(MAIN, ShellMsg::SetMessageTextSize(size));
        self.settle();
    }

    fn scroll_up(&mut self, window: WindowId, lines: f32) {
        let node = self.running.node(window, target_ids::TIMELINE).unwrap();
        let bounds = self.running.host.with_document(window, |document| {
            let world = document.context().world();
            world.node_viewport_bounds(node).unwrap()
        });
        let at = bounds.unwrap().unwrap();
        for _ in 0..20 {
            let wheel = WheelInput {
                pointer_id: PointerId(0),
                x: at.x + at.width / 2.0,
                y: at.y + at.height / 2.0,
                delta_x: 0.0,
                delta_y: lines,
                unit: WheelUnit::Lines,
                modifiers: InputModifiers::default(),
            };
            let host = &mut self.running.host;
            host.input(window, InputPayload::Wheel(wheel), None)
                .unwrap();
            self.running.turn();
        }
        self.settle();
    }

    /// The marked replies on screen from the top, and where each starts.
    fn marks(&self, window: WindowId) -> Vec<(usize, f32)> {
        let node = self.running.node(window, target_ids::TIMELINE).unwrap();
        let bounds = self.running.host.with_document(window, |document| {
            let world = document.context().world();
            world.node_viewport_bounds(node).unwrap()
        });
        let port = bounds.unwrap().unwrap();
        let mut marks: Vec<_> = self
            .running
            .host
            .accessibility(window)
            .into_iter()
            .filter_map(|node| {
                let said = [&node.label, &node.value].into_iter().flatten();
                let mark = said
                    .filter_map(|said| said.split("mark-").nth(1))
                    .find_map(|rest| rest.get(..2)?.parse().ok())?;
                let bounds = node.bounds;
                let is_shown = bounds.y + bounds.height > port.y && bounds.y < port.y + port.height;
                is_shown.then_some((mark, bounds.y))
            })
            .collect();
        marks.sort_by(|a, b| a.1.total_cmp(&b.1));
        marks.dedup_by_key(|mark| mark.0);
        marks
    }

    fn assert_stays(&self, window: WindowId, before: &[(usize, f32)]) {
        let (mark, top) = before[0];
        let after = self.marks(window);
        let now = after.iter().find(|(shown, _)| *shown == mark);
        assert!(
            now.is_some_and(|(_, now)| (now - top).abs() < 60.0),
            "{before:?} -> {after:?}"
        );
    }
}

#[test]
fn a_new_text_size_keeps_the_place_in_a_long_conversation() {
    let mut reading = Reading::open();
    let other = reading.other;
    assert_eq!(reading.marks(other).last().unwrap().0, TURNS - 1);

    // At the end it stays at the end, while a reply is coming in as well.
    let live = |reading: &mut Reading, lines: usize| {
        let mut stream = LiveConversationStreamState::empty(&reading.conversation);
        stream.reply_text = format!("mark-99\n\n{}", "- 正在写入的一行\n".repeat(lines));
        let store = reading.running.store(other).conversation().live();
        store
            .generating_conversation_ids()
            .set(vec![reading.conversation.clone()]);
        store
            .live_streams()
            .set([(reading.conversation.clone(), stream)].into());
        reading.settle();
    };
    live(&mut reading, 4);
    let height = |reading: &Reading| {
        let marks = reading.marks(other);
        marks[marks.len() - 1].1
    };
    let standard = height(&reading);
    reading.choose(MessageTextSize::ExtraLarge);
    assert_eq!(reading.marks(other).last().unwrap().0, 99);
    assert!(height(&reading) < standard, "the reply grew upwards");
    live(&mut reading, 5);
    assert_eq!(reading.marks(other).last().unwrap().0, 99);
    let store = reading.running.store(other).conversation().live();
    store.generating_conversation_ids().set(Vec::new());
    store.live_streams().set(Default::default());
    reading.choose(MessageTextSize::Standard);

    reading.scroll_up(other, 6.0);
    let before = reading.marks(other);
    assert!((5..TURNS - 5).contains(&before[0].0), "{before:?}");
    for size in [
        MessageTextSize::ExtraLarge,
        MessageTextSize::Small,
        MessageTextSize::Standard,
    ] {
        reading.choose(size);
        reading.assert_stays(other, &before);
    }

    // The heights that were only estimated so far do not make it jump.
    reading.choose(MessageTextSize::ExtraLarge);
    // How far the same wheel turns go depends on how fast they follow each other.
    for _ in 0..5 {
        reading.scroll_up(other, 60.0);
        if reading.marks(other)[0].0 == 0 {
            return;
        }
    }
    panic!("the start is out of reach: {:?}", reading.marks(other));
}

#[test]
fn the_place_in_the_conversation_survives_a_visit_to_the_settings() {
    let mut reading = Reading::open();
    reading.scroll_up(MAIN, 6.0);
    let before = reading.marks(MAIN);
    assert!((5..TURNS - 5).contains(&before[0].0), "{before:?}");
    let go = |reading: &mut Reading, tab| {
        reading.running.send(MAIN, ShellMsg::SelectTab(tab));
        reading.settle();
    };
    go(&mut reading, WorkbenchTab::Settings);
    reading.choose(MessageTextSize::Large);
    go(&mut reading, WorkbenchTab::Conversation);
    reading.assert_stays(MAIN, &before);
}

#[test]
fn the_text_size_reaches_every_window_and_the_next_start() {
    let (home, root) = (tempfile::tempdir().unwrap(), repository());
    let adapter = ScriptedAdapter::with_script(|_| text("好的。"));
    {
        let app = open_app(home.path(), root.path(), &adapter, |_| {});
        let conversation = {
            let harness = app.harness_arc();
            let harness = harness.read().unwrap();
            let project = harness.list_projects().unwrap()[0].id.clone();
            harness.create_conversation(Some(&project), "one").unwrap()
        };
        let mut running = Running::with(app, Vec::new());
        let other = running.open_window(conversation.id.as_str());
        let shown = |running: &Running| {
            [MAIN, other].map(|window| {
                let shell = running.store(window).shell();
                shell.message_text_size().get_untracked()
            })
        };
        let choose = |running: &mut Running, message: ShellMsg, size| {
            running.send(MAIN, message);
            running.turn_until("both windows show the size", |running| {
                shown(running) == [size; 2]
            });
        };
        let large = MessageTextSize::Large;
        choose(&mut running, ShellMsg::SetMessageTextSize(large), large);
        let saved = || crate::app::read_appearance_settings_from_home(home.path());
        let changed = AppearanceEvent::WorkspaceCorners(false);
        running.send(MAIN, ShellMsg::ApplyAppearanceEvent(changed));
        running.turn_until("the corners are saved", |_| saved() != Default::default());
        let reset = ShellMsg::ApplyAppearanceEvent(AppearanceEvent::Reset);
        choose(&mut running, reset, MessageTextSize::Standard);
        running.turn_until("the reset is saved", |_| saved() == Default::default());
        let small = MessageTextSize::Small;
        choose(&mut running, ShellMsg::SetMessageTextSize(small), small);
        running.turn_for(Duration::from_millis(500));
    }
    let prefs = crate::app::read_workspace_layout_prefs_from_home(home.path());
    assert_eq!(prefs.message_text_size, MessageTextSize::Small);
}
