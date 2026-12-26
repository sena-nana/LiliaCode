//! What a task gets from principles, outputs and the note of its milestone at once.

use lilia_contracts::AssetUsage;

use super::outputs::{open_page, screenshot, write};
use super::principles::content;
use super::*;

/// Set `LILIA_PROJECT_PAGE_SNAPSHOT_DIR` to keep the images.
#[test]
fn a_note_leads_to_a_task_with_its_principles_and_outputs() {
    assert!(gpu_probe().available, "offscreen GPU adapter unavailable");
    let adapter = ScriptedAdapter::new(vec![text("完成")]);
    let mut page = Page::open_with_browser(&adapter);
    let calls = vec![write("src/entry.rs", "1"), open_page(), screenshot()];
    let conversation = page.work(&adapter, "合并写入入口", calls);
    let task = page.task_of(&[&conversation]);
    let milestone = page.add_milestone("统一写入", |new| {
        new.description = Some("界面、代理和自动化都从同一个入口修改任务。".into());
    });
    page.change(
        &task.id,
        TaskChange::SetMilestone(Some(milestone.id.clone())),
    );
    page.add_principle(
        AssetUsage::Always,
        content("界面不显示技术说明", "内容", "所有界面文字"),
    );
    let long = "后台工作可以取消，取消以后不留下写了一半的文件，也不影响已经排队的其他工作";
    let chosen = page.add_principle(AssetUsage::WithTask, content(long, "内容", ""));
    page.note(&milestone, "写入入口已经合并，旧的调用还没有移除。");
    page.change(&task.id, TaskChange::SetPrinciples(vec![chosen.id]));
    let open_note = |page: &mut Page| {
        page.show_tab(ProjectPageView::Milestones);
        page.desk.layout();
        if !page.is_shown(target_ids::MILESTONE_NOTE_SOURCE) {
            page.click(target_ids::MILESTONE_NOTE_BASIS);
        }
    };
    let noted = target_ids::milestone_note_task_target_id(task.id.as_str());

    let mut snapshots = OffscreenSnapshots::new().unwrap();
    for (name, theme) in [
        ("dark", ThemeAppearance::Dark),
        ("light", ThemeAppearance::Light),
    ] {
        page.desk
            .document
            .context_mut()
            .set_theme_tokens(builtin_theme_arc(theme))
            .unwrap();
        for width in [1280, 560] {
            page.desk.viewport = Size::new(width, 1000);
            let mut shot = |page: &mut Page, step: &str| {
                page.handle_program_messages();
                page.desk.layout();
                snapshot(
                    &mut page.desk,
                    &mut snapshots,
                    "LILIA_PROJECT_PAGE_SNAPSHOT_DIR",
                    &format!("together-{step}-{name}-{width}"),
                );
            };
            open_note(&mut page);
            // Choosing principles does not make the note outdated.
            assert!(!page.is_shown(target_ids::MILESTONE_NOTE_ASK));
            shot(&mut page, "note");
            page.click(&noted);
            page.handle_program_messages();
            assert_eq!(page.tab(), ProjectPageView::Tasks);
            assert!(page.is_shown(target_ids::TASK_PRINCIPLES));
            shot(&mut page, "task");
            page.click(target_ids::TASK_OUTPUTS);
            shot(&mut page, "outputs");
            assert!(page.is_shown(target_ids::OUTPUTS_TITLE));
            page.click(target_ids::TASK_CLOSE);
        }
    }
}
