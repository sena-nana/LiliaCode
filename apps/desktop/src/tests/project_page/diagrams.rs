use lilia_contracts::{
    AssetContent, AssetKind, AssetUsage, Diagram, DiagramEdge, DiagramNode, ProjectAsset,
};
use lilia_product::{AssetChange, AssetPatch, DIAGRAM_MAX_CHARS, DIAGRAM_MAX_NODES, NewAsset};

use super::principles::{row, version};
use super::*;
use crate::messages::AssetMsg;
use crate::store::{
    AssetsStoreStoreFields, DiagramPart, asset_untracked, merged_diagram, new_asset_key,
    parts_left_out,
};
use target_ids::{
    ASSET_CANCEL, ASSET_HISTORY, ASSET_SAVE, ASSET_TITLE, DIAGRAM_ADD_EDGE, DIAGRAM_ADD_NODE,
    DIAGRAM_EDGE_FROM, DIAGRAM_EDGE_NOTE, DIAGRAM_EDGE_TO, DIAGRAM_ENLARGE, DIAGRAM_LET_AGENT,
    DIAGRAM_LOST_SEEN, DIAGRAM_NODE_NAME, DIAGRAM_NODE_NOTE, DIAGRAM_NOTE, DIAGRAM_PART_DONE,
    DIAGRAMS_EMPTY_LET_AGENT, DIAGRAMS_EMPTY_NEW, DIAGRAMS_NEW, TASK_DROP_EDITS, TASK_KEEP_EDITS,
    VERSIONS_BACK, VERSIONS_RESTORE,
};

fn node(id: &str, name: &str, note: &str) -> DiagramNode {
    DiagramNode {
        id: id.into(),
        name: name.into(),
        note: note.into(),
        path: String::new(),
    }
}

fn edge(from: &str, to: &str, note: &str) -> DiagramEdge {
    DiagramEdge {
        from: from.into(),
        to: to.into(),
        note: note.into(),
    }
}

/// Three that write through one entry into the data.
fn writes() -> Diagram {
    Diagram {
        title: "写入流程".into(),
        nodes: vec![
            node("in", "写入入口", "检查版本并写入"),
            node("ui", "界面", "项目页和任务详情"),
            node("ai", "代理", "修改前需要批准"),
            node("auto", "自动化", ""),
            node("db", "数据库", ""),
        ],
        edges: vec![
            edge("ui", "in", "修改任务"),
            edge("ai", "in", ""),
            edge("auto", "in", ""),
            edge("in", "db", ""),
        ],
        ..Diagram::default()
    }
}

fn becomes(diagram: Diagram) -> AssetChange {
    AssetChange::Edit(AssetPatch {
        content: Some(AssetContent::Diagram(diagram)),
        usage: None,
    })
}

fn drawn(asset: &ProjectAsset) -> &Diagram {
    asset.current.content.as_diagram().unwrap()
}

fn menu_of(id: &str) -> String {
    target_ids::diagram_part_menu_target_id(&DiagramPart::Node(id.into()))
}

fn choice(id: &str) -> String {
    target_ids::diagram_edge_choice_target_id(id)
}

impl Page {
    fn add_diagram(&mut self, diagram: Diagram) -> ProjectAsset {
        let command = ProductCommand::CreateAsset(NewAsset {
            project_id: self.project.clone(),
            content: AssetContent::Diagram(diagram),
            usage: AssetUsage::Disabled,
        });
        let asset = self.run_on_asset(Actor::User, command).unwrap();
        self.desk.send(ProjectPageMsg::Reload);
        self.handle_program_messages();
        asset
    }

    fn open_node(&mut self, id: &str) {
        self.click(&menu_of(id));
        let part = DiagramPart::Node(id.into());
        self.click(&target_ids::diagram_part_edit_target_id(&part));
    }

    fn remove_node(&mut self, id: &str) {
        self.click(&menu_of(id));
        let part = DiagramPart::Node(id.into());
        self.click(&target_ids::diagram_part_remove_target_id(&part));
    }

    /// What the user sees, saved or not.
    fn edited(&self, asset: &ProjectAsset) -> Diagram {
        let store = self.desk.store();
        crate::store::edited_diagram_untracked(store, asset.id.as_str()).unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(self._workspace.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn outdated_commit(&self) -> Option<String> {
        let assets = self.desk.store().project_page().assets();
        assets.outdated_commit().get_untracked()
    }

    fn is_enlarged(&self) -> bool {
        let assets = self.desk.store().project_page().assets();
        assets.enlarged().get_untracked().is_some()
    }

    /// Where the picture in its full size is scrolled to, and how far it can be.
    fn enlarged_scroll(&mut self) -> ([f32; 2], [f32; 2]) {
        self.desk.layout();
        let session = self.desk.app.window_session(WindowId::PRIMARY).unwrap();
        let world = self.desk.document.context().world();
        let dialog = session
            .targets
            .mounted_node_id(world, target_ids::DIAGRAM_DIALOG);
        let mut below = vec![dialog.unwrap()];
        while let Some(node) = below.pop() {
            if let Some(size) = world.scroll_metrics(node) {
                let at = world.scroll_offset(node).unwrap_or_default();
                let reach = |content: f32, viewport: f32| (content - viewport).max(0.0);
                let x = reach(size.content_width, size.viewport_width);
                let y = reach(size.content_height, size.viewport_height);
                return ([at.x, at.y], [x, y]);
            }
            below.extend(world.node(node).into_iter().flat_map(|node| node.children));
        }
        panic!("the picture does not scroll");
    }

    fn prompt(&self) -> String {
        let composer = self.desk.store().conversation().composer();
        composer.draft_prompt().get_untracked()
    }
}

#[test]
fn a_diagram_is_drawn_from_its_parts() {
    let mut page = Page::open_design();
    page.click(DIAGRAMS_EMPTY_NEW);
    assert!(page.is_focused(ASSET_TITLE));
    page.type_text("写入");
    assert!(page.is_disabled(ASSET_SAVE));
    assert!(page.is_disabled(DIAGRAM_ADD_EDGE));
    for name in ["界面", "入口"] {
        page.click(DIAGRAM_ADD_NODE);
        assert!(page.is_focused(DIAGRAM_NODE_NAME));
        page.type_text(name);
        page.click(DIAGRAM_PART_DONE);
    }
    page.click(DIAGRAM_ADD_EDGE);
    assert!(page.is_focused(DIAGRAM_EDGE_FROM));
    assert!(page.is_disabled(ASSET_SAVE), "it has no ends yet");
    let key = new_asset_key(AssetKind::Diagram, page.project.as_str());
    let content = page.draft_of(&key).unwrap().content;
    let nodes = content.as_diagram().unwrap().nodes.clone();
    for (end, node) in [(DIAGRAM_EDGE_FROM, &nodes[0]), (DIAGRAM_EDGE_TO, &nodes[1])] {
        page.click(end);
        page.click(&choice(&node.id));
    }
    page.type_into(DIAGRAM_EDGE_NOTE, "修改任务");
    page.click(ASSET_SAVE);

    let created = page.assets();
    let saved = drawn(&created[0]);
    assert_eq!(saved.edges, [edge(&nodes[0].id, &nodes[1].id, "修改任务")]);
    assert_eq!(saved.commit, None);
    assert_eq!(created[0].usage, AssetUsage::Disabled);
    assert_eq!(page.selected_asset(), created[0].id.as_str());
    assert_eq!(page.name(&row(&created[0])), "写入，2 个部分，版本 1");
}

#[test]
fn a_node_goes_with_its_edges_once_the_user_agrees() {
    let mut page = Page::open_design();
    let mut diagram = writes();
    diagram.nodes.push(node("alone", "单独的部分", ""));
    let asset = page.add_diagram(diagram);
    page.click(&row(&asset));
    page.remove_node("alone");
    assert!(!page.asks());
    assert_eq!(page.edited(&asset).nodes.len(), 5);

    page.remove_node("in");
    let shell = page.desk.store().shell();
    let asked = shell.confirm_message().get_untracked();
    assert_eq!(asked, "相关的 4 条连线也会删除。");
    page.click(target_ids::CONFIRM_DIALOG_CANCEL);
    assert_eq!(page.edited(&asset).edges.len(), 4);
    page.remove_node("in");
    page.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    assert_eq!(page.edited(&asset).edges, []);
    assert_eq!(page.asset(&asset.id), asset, "nothing is saved yet");
    page.click(ASSET_SAVE);
    assert_eq!(drawn(&page.asset(&asset.id)).nodes.len(), 4);
}

#[test]
fn edits_of_a_diagram_go_on_top_of_those_of_an_agent() {
    let mut page = Page::open_design();
    let asset = page.add_diagram(writes());
    page.click(&row(&asset));
    page.open_node("in");
    page.type_into(DIAGRAM_NODE_NAME, "唯一入口");
    let mut theirs = writes();
    theirs.nodes[0].note = "也检查权限".into();
    theirs.nodes.push(node("log", "日志", ""));
    theirs.edges.push(edge("in", "log", ""));
    page.agent_writes(&asset, becomes(theirs));
    page.hear_of(&asset);
    assert!(page.is_disabled(ASSET_SAVE));
    page.click(TASK_KEEP_EDITS);
    page.click(ASSET_SAVE);
    let saved = page.asset(&asset.id);
    assert_eq!(saved.current.number, 3);
    let saved = drawn(&saved);
    assert_eq!(saved.nodes[0], node("in", "唯一入口", "也检查权限"));
    assert_eq!((saved.nodes.len(), saved.edges.len()), (6, 5));

    page.type_into(DIAGRAM_NOTE, "不要的");
    page.agent_writes(&asset, becomes(writes()));
    page.hear_of(&asset);
    page.click(TASK_DROP_EDITS);
    assert_eq!(page.edited(&asset).nodes, writes().nodes);
}

#[test]
fn an_edge_of_the_user_brings_back_the_node_that_others_deleted() {
    let seen = writes();
    let mut own = seen.clone();
    own.nodes.push(node("new", "新的", ""));
    own.edges.push(edge("new", "auto", ""));
    own.nodes.retain(|node| node.id != "ui");
    own.edges.retain(|edge| !edge.touches("ui"));
    let mut theirs = seen.clone();
    theirs.nodes.retain(|node| node.id != "auto");
    theirs.edges.retain(|edge| !edge.touches("auto"));
    theirs.edges.push(edge("ui", "db", ""));
    let merged = merged_diagram(&seen, &own, &theirs);
    let nodes: Vec<_> = merged.nodes.iter().map(|node| node.id.as_str()).collect();
    assert_eq!(nodes, ["in", "ai", "db", "new", "auto"]);
    // Theirs to a node that the user deleted has no place any more.
    assert_eq!(
        merged.edges,
        [
            edge("ai", "in", ""),
            edge("in", "db", ""),
            edge("new", "auto", "")
        ]
    );
}

#[test]
fn what_goes_with_a_removed_node_is_told() {
    let mut page = Page::open_design();
    let asset = page.add_diagram(writes());
    page.click(&row(&asset));
    page.remove_node("ui");
    page.click(target_ids::CONFIRM_DIALOG_CONFIRM);
    let mut theirs = writes();
    theirs.nodes[1].note = "也包括设计页".into();
    theirs.edges.push(edge("db", "ui", ""));
    theirs.edges.push(edge("db", "ai", ""));
    page.agent_writes(&asset, becomes(theirs));
    page.hear_of(&asset);
    page.click(TASK_KEEP_EDITS);
    let draft = page.draft_of(asset.id.as_str()).unwrap();
    let left_out = |names: &str| format!("你删除了相关的节点或连线，所以没有保留：{names}。");
    let told = draft.lost_text().unwrap();
    assert_eq!(told, left_out("节点“界面”、连线“数据库 → 界面”"));

    let mut theirs = drawn(&page.asset(&asset.id)).clone();
    theirs.nodes[1].name = "窗口".into();
    theirs.edges.retain(|one| !one.joins(&edge("db", "ui", "")));
    page.agent_writes(&asset, becomes(theirs));
    page.hear_of(&asset);
    page.click(TASK_KEEP_EDITS);
    let draft = page.draft_of(asset.id.as_str()).unwrap();
    assert_eq!(draft.lost_text().unwrap(), left_out("节点“窗口”"));

    page.click(DIAGRAM_LOST_SEEN);
    assert!(!page.is_shown(DIAGRAM_LOST_SEEN));
    assert!(page.edited(&asset).node("ui").is_none());
    page.click(ASSET_SAVE);
    let saved = page.asset(&asset.id);
    assert!(drawn(&saved).edges.contains(&edge("db", "ai", "")));
}

#[test]
fn the_fields_of_a_node_close_when_an_agent_deletes_it() {
    let mut page = Page::open_design();
    let asset = page.add_diagram(writes());
    page.click(&row(&asset));
    page.open_node("ui");
    let mut theirs = writes();
    theirs.nodes.remove(1);
    theirs.edges.remove(0);
    page.agent_writes(&asset, becomes(theirs));
    page.hear_of(&asset);
    assert!(page.is_focused(DIAGRAM_ADD_NODE));
    page.agent_writes(&asset, becomes(writes()));
    page.hear_of(&asset);
    assert!(!page.is_shown(DIAGRAM_NODE_NAME));
}

#[test]
fn the_full_size_starts_at_what_is_edited() {
    let mut page = Page::open_design();
    let mut tree = Diagram {
        title: "很多部分".into(),
        ..Diagram::default()
    };
    for at in 0..40_usize {
        let id = at.to_string();
        tree.nodes.push(node(&id, &format!("第 {at} 个部分"), ""));
        if at > 0 {
            tree.edges.push(edge(&((at - 1) / 3).to_string(), &id, ""));
        }
    }
    let asset = page.add_diagram(tree);
    page.click(&row(&asset));
    page.click(DIAGRAM_ENLARGE);
    let (root, reach) = page.enlarged_scroll();
    assert_eq!(root[0], 0.0);
    assert!(
        (root[1] - reach[1] / 2.0).abs() < 20.0,
        "{root:?} {reach:?}"
    );
    page.route("Escape", false);
    page.handle_program_messages();

    page.open_node("39");
    page.click(DIAGRAM_ENLARGE);
    let (leaf, reach) = page.enlarged_scroll();
    assert!(
        leaf[1] < root[1] / 2.0 || leaf[1] > root[1] * 1.5,
        "{leaf:?}"
    );
    assert_eq!(leaf[0], reach[0]);

    let mut theirs = drawn(&asset).clone();
    theirs.nodes[3].name = "新的".into();
    page.agent_writes(&asset, becomes(theirs));
    page.hear_of(&asset);
    assert!(page.is_enlarged());
    let (stays, _) = page.enlarged_scroll();
    assert!((stays[1] - leaf[1]).abs() < 1.0, "{leaf:?} {stays:?}");
}

#[test]
fn an_edge_the_user_removed_is_told_when_others_wrote_on_it() {
    let seen = writes();
    let mut own = seen.clone();
    let mut theirs = seen.clone();
    theirs.edges[0].note = "另一种说法".into();
    let removed = DiagramPart::of_edge(&own.edges.remove(0));
    let merged = merged_diagram(&seen, &own, &theirs);
    assert_eq!(parts_left_out(&seen, &merged, &theirs), [removed]);
}

#[test]
fn an_older_diagram_comes_back_with_the_code_it_describes() {
    let mut page = Page::open_design();
    page.git(&["init", "-q"]);
    page.git(&["commit", "-q", "--allow-empty", "-m", "first"]);
    let first = page.git(&["rev-parse", "HEAD"]);
    page.click(DIAGRAMS_EMPTY_NEW);
    page.type_into(ASSET_TITLE, "写入");
    page.click(DIAGRAM_ADD_NODE);
    page.type_into(DIAGRAM_NODE_NAME, "入口");
    page.click(ASSET_SAVE);
    let asset = page.assets().remove(0);
    assert_eq!(drawn(&asset).commit.as_ref(), Some(&first));
    assert_eq!(page.outdated_commit(), None);
    let short = &first[..7];
    let spoken = format!("写入，1 个部分，对应提交 {short}，版本 1");
    assert_eq!(page.name(&row(&asset)), spoken);

    page.git(&["commit", "-q", "--allow-empty", "-m", "second"]);
    page.click(target_ids::TASK_CLOSE);
    page.click(&row(&asset));
    assert_eq!(page.outdated_commit().as_ref(), Some(&first));
    page.type_into(DIAGRAM_NOTE, "只有一条路");
    page.click(ASSET_SAVE);
    let second = page.git(&["rev-parse", "HEAD"]);
    let saved = page.asset(&asset.id);
    assert_eq!(drawn(&saved).commit.as_ref(), Some(&second));
    assert_eq!(page.outdated_commit(), None);

    page.click(ASSET_HISTORY);
    page.click(&version(1));
    page.click(VERSIONS_RESTORE);
    let restored = page.asset(&asset.id);
    assert_eq!(restored.current.number, 3);
    assert_eq!(restored.current.content, asset.current.content);
    assert_eq!(page.outdated_commit(), Some(first));

    // Nobody can tell without the commit.
    let mut foreign = writes();
    foreign.commit = Some("0123456789".into());
    page.agent_writes(&asset, becomes(foreign));
    page.hear_of(&asset);
    assert_eq!(page.outdated_commit(), None);
}

#[test]
fn the_user_sends_the_request_to_the_agent() {
    let mut page = Page::open_design();
    page.click(DIAGRAMS_EMPTY_LET_AGENT);
    assert!(page.prompt().contains("架构图"));
    let conversation = ConversationId::new(page.desk.active()).unwrap();
    let messages =
        page.with_harness(|harness| harness.conversation_messages(&conversation).unwrap());
    assert!(messages.is_empty());

    page.show();
    page.show_tab(ProjectPageView::Design);
    let asset = page.add_diagram(writes());
    page.click(&row(&asset));
    page.click(DIAGRAM_LET_AGENT);
    assert!(page.prompt().contains("“写入流程”"));
    assert_ne!(page.desk.active(), conversation.as_str());
    assert_eq!(page.asset(&asset.id), asset);
}

#[test]
fn a_diagram_is_edited_by_keyboard() {
    let mut page = Page::open_design();
    let asset = page.add_diagram(writes());
    page.click(&row(&asset));
    page.press_enter_at(DIAGRAM_ADD_NODE);
    assert!(page.is_focused(DIAGRAM_NODE_NAME));
    page.type_text("日志");
    page.press_enter_at(DIAGRAM_PART_DONE);
    let added = page.edited(&asset).nodes.pop().unwrap();
    assert_eq!(added.name, "日志");
    assert!(page.is_focused(&menu_of(&added.id)));
    page.press_enter_at(DIAGRAM_ENLARGE);
    assert!(page.is_enlarged());
    page.route("Escape", false);
    page.handle_program_messages();
    assert!(!page.is_enlarged());
}

#[test]
fn a_held_enter_picks_no_end_of_an_edge() {
    let mut page = Page::open_design();
    let asset = page.add_diagram(writes());
    page.click(&row(&asset));
    page.click(DIAGRAM_ADD_EDGE);
    page.press_enter_at(DIAGRAM_EDGE_FROM);
    let from = |page: &Page| page.edited(&asset).edges.pop().unwrap().from;
    let session = page.desk.app.window_session(WindowId::PRIMARY).unwrap();
    let document = session.document;
    let mut held = key("Enter", false);
    held.repeat = true;
    let cx = page.desk.document.context_mut();
    let mut input = HeadlessInput::bind(cx, document);
    input.route(cx, InputPayload::Key(held)).unwrap();
    page.handle_program_messages();
    assert_eq!(from(&page), "");
    page.route("Enter", false);
    assert_eq!(from(&page), "in");
    assert!(target_ids::takes_single_presses(DIAGRAM_EDGE_FROM));
}

#[test]
fn a_diagram_that_cannot_be_saved_says_so_and_stays() {
    let mut page = Page::open_design();
    let mut diagram = writes();
    diagram.edges.clear();
    diagram.nodes = (0..DIAGRAM_MAX_NODES)
        .map(|at| node(&at.to_string(), &format!("第 {at} 个"), ""))
        .collect();
    let asset = page.add_diagram(diagram);
    page.click(&row(&asset));
    assert!(page.is_disabled(DIAGRAM_ADD_NODE));
    page.open_node("0");
    page.type_into(DIAGRAM_NODE_NOTE, &"长".repeat(DIAGRAM_MAX_CHARS));
    assert!(page.is_disabled(ASSET_SAVE));
    page.type_into(DIAGRAM_NODE_NOTE, "短");
    assert!(!page.is_disabled(ASSET_SAVE));
    page.type_into(DIAGRAM_NODE_NAME, "第 1 个");
    assert!(page.is_disabled(ASSET_SAVE), "two have the same name");
    let problem = page.draft_of(asset.id.as_str()).unwrap().problem();
    assert_eq!(problem.as_deref(), Some("有两个节点叫“第 1 个”"));
    page.desk.send(AssetMsg::Save(asset.id.as_str().to_owned()));
    page.handle_program_messages();
    assert_eq!(page.versions(&asset), 1);
    let store = page.desk.store();
    assert!(asset_untracked(store, asset.id.as_str()).is_some());
    assert_eq!(page.edited(&asset).nodes[0].note, "短");
}

/// Set `LILIA_PROJECT_PAGE_SNAPSHOT_DIR` to keep the images.
#[test]
fn diagrams_fit_in_both_themes() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let mut page = Page::open_design();
    let mut snapshots = OffscreenSnapshots::new().unwrap();
    let themes = [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ];
    let sizes = [1280, 560];
    let set = |page: &mut Page, theme, width| {
        let cx = page.desk.document.context_mut();
        cx.set_theme_tokens(builtin_theme_arc(theme)).unwrap();
        page.desk.viewport = Size::new(width, 800);
        page.show_tab(ProjectPageView::Design);
        page.desk.layout();
    };
    let mut shot = |page: &mut Page, step: &str, width: u32, name: &str| {
        page.handle_program_messages();
        page.desk.layout();
        snapshot(
            &mut page.desk,
            &mut snapshots,
            "LILIA_PROJECT_PAGE_SNAPSHOT_DIR",
            &format!("diagram-{step}-{width}-{name}"),
        );
    };
    for (name, theme) in themes {
        for width in sizes {
            set(&mut page, theme, width);
            shot(&mut page, "empty", width, name);
        }
    }

    page.git(&["init", "-q"]);
    page.git(&["commit", "-q", "--allow-empty", "-m", "first"]);
    let mut diagram = writes();
    diagram.commit = Some(page.git(&["rev-parse", "HEAD"]));
    page.git(&["commit", "-q", "--allow-empty", "-m", "second"]);
    let main = page.add_diagram(Diagram::clone(&diagram));
    diagram.nodes[4].name = "共享数据库".into();
    diagram.edges.remove(1);
    diagram.note = "所有修改都经过同一个入口。".into();
    page.agent_writes(&main, becomes(diagram.clone()));

    // Rounds, a part of its own and names that need several lines.
    let long = "负责把所有来源的修改合并到同一个事务里并在失败时全部撤销的部分";
    let mut hard = writes();
    hard.title = long.into();
    hard.nodes.push(node("long", long, long));
    hard.nodes.push(node("alone", "没有连线的部分", ""));
    hard.edges.push(edge("db", "ui", ""));
    hard.edges.push(edge("in", "in", ""));
    hard.edges.push(edge("db", "long", long));
    let hard = page.add_diagram(hard);
    let mut many = Diagram {
        title: "很多部分".into(),
        ..Diagram::default()
    };
    for at in 0..DIAGRAM_MAX_NODES {
        let id = at.to_string();
        many.nodes.push(node(&id, &format!("第 {at} 个部分"), ""));
        if at > 0 {
            many.edges.push(edge(&((at - 1) / 3).to_string(), &id, ""));
        }
    }
    let mut long_chain = many.clone();
    long_chain.title = "画不下的图".into();
    for (at, node) in long_chain.nodes.iter_mut().enumerate() {
        node.name = format!("{at}{}", "名称很长".repeat(14));
    }
    let ends = (1..DIAGRAM_MAX_NODES).map(|at| (at - 1, at));
    let edges = ends.map(|(from, to)| edge(&from.to_string(), &to.to_string(), ""));
    long_chain.edges = edges.collect();
    let many = page.add_diagram(many);
    let long_chain = page.add_diagram(long_chain);
    for (name, theme) in themes {
        for width in sizes {
            set(&mut page, theme, width);
            shot(&mut page, "list", width, name);
            page.click(target_ids::DESIGN_NEW);
            shot(&mut page, "menu", width, name);
            page.click(target_ids::DESIGN_NEW);
            page.click(&row(&main));
            assert!(page.outdated_commit().is_some());
            shot(&mut page, "detail", width, name);
            page.open_node("in");
            shot(&mut page, "node", width, name);
            page.type_into(DIAGRAM_NODE_NOTE, "检查版本、权限并写入");
            page.click(DIAGRAM_ADD_EDGE);
            page.click(DIAGRAM_EDGE_FROM);
            shot(&mut page, "edge", width, name);
            page.click(&choice("db"));
            let mut theirs = diagram.clone();
            theirs.note = format!("代理在 {width} 写的 {name}");
            page.agent_writes(&main, becomes(theirs));
            page.hear_of(&main);
            shot(&mut page, "conflict", width, name);
            page.click(TASK_DROP_EDITS);
            page.remove_node("in");
            page.click(target_ids::CONFIRM_DIALOG_CONFIRM);
            let mut theirs = diagram.clone();
            theirs.nodes[0].note = format!("也检查权限 {width} {name}");
            theirs.edges.push(edge("db", "in", ""));
            page.agent_writes(&main, becomes(theirs));
            page.hear_of(&main);
            page.click(TASK_KEEP_EDITS);
            page.click(target_ids::TASK_CLOSE);
            page.click(&row(&main));
            shot(&mut page, "lost", width, name);
            page.click(TASK_DROP_EDITS);
            page.remove_node("in");
            shot(&mut page, "remove", width, name);
            page.click(target_ids::CONFIRM_DIALOG_CANCEL);
            page.click(ASSET_HISTORY);
            page.click(&version(1));
            shot(&mut page, "changes", width, name);
            page.click(VERSIONS_BACK);
            page.click(target_ids::TASK_CLOSE);
            for (step, asset) in [("hard", &hard), ("many", &many)] {
                page.click(&row(asset));
                shot(&mut page, step, width, name);
                page.click(DIAGRAM_ENLARGE);
                shot(&mut page, &format!("{step}-large"), width, name);
                page.route("Escape", false);
                page.handle_program_messages();
                page.click(target_ids::TASK_CLOSE);
            }
            page.click(&row(&long_chain));
            assert!(!page.is_shown(DIAGRAM_ENLARGE));
            assert!(page.is_shown(DIAGRAM_ADD_EDGE) && page.is_shown(DIAGRAM_ADD_NODE));
            shot(&mut page, "failed", width, name);
            page.click(target_ids::TASK_CLOSE);
            page.open_new(DIAGRAMS_NEW);
            shot(&mut page, "new", width, name);
            page.click(ASSET_CANCEL);
        }
    }
}

#[test]
fn a_shortcut_does_not_replace_an_open_dialog() {
    type Open<'a> = &'a dyn Fn(&mut Page);

    let mut page = Page::open_design();
    let asset = page.add_diagram(writes());
    let milestone = page.add_milestone("阶段 2", |_| {});
    let first = page.add_to("统一写入入口", &milestone);
    let second = page.add("旧调用方改用新入口", |task| {
        task.depends_on = vec![first.id.clone()];
    });
    page.click(&row(&asset));
    let shown = page.desk.store().project_page();
    let [milestone, second] = [milestone.id.as_str(), second.id.as_str()].map(str::to_owned);
    let dialogs: [(&str, Open<'_>); 4] = [
        ("enlarged", &|page| page.click(DIAGRAM_ENLARGE)),
        ("new milestone", &|_| shown.new_milestone_open().set(true)),
        ("complete early", &|_| {
            shown.complete_early().set(Some(milestone.clone()));
        }),
        ("start early", &|_| {
            shown.start_early().set(Some(second.clone()))
        }),
    ];
    for (name, open) in dialogs {
        open(&mut page);
        page.handle_program_messages();
        let cx = page.desk.document.context_mut();
        let app = &mut page.desk.app;
        let palette = key("k", true);
        app.handle_key_shortcut(WindowId::PRIMARY, cx, None, &palette, false)
            .unwrap();
        page.handle_program_messages();
        let cx = page.desk.document.context();
        let is_open = page
            .desk
            .app
            .is_command_palette_active(WindowId::PRIMARY, cx);
        assert!(!is_open.unwrap(), "{name}");
        page.route("Escape", false);
    }
}
