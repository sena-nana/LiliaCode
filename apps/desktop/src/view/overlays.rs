use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::runtime::view::{EntityRef, IntoView, Store, StorePath, button, when, widget};
use nana_ui::runtime::{
    CommandPalette, CommandPaletteEvent, CommandPaletteItem, ConfirmDialog, ConfirmIntent,
    DialogToggled, Drawer, DrawerSide, ImageViewer, ImageViewerContent, ImageViewerEvent,
    LengthSpec, ScrollAxes, ScrollView, Stack, Text, WhiteSpaceSpec,
};

use crate::messages::{ConversationMsg, DesktopMessage, SettingsMsg, ShellMsg, TerminalBrowserMsg};
use crate::store::{
    BrowserStoreStoreFields, ConversationOverlaysStoreStoreFields, ConversationStoreStoreFields,
    SettingsEditor, SettingsStoreStoreFields, ShellStoreStoreFields, ToolsStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields,
};
use crate::target_ids;

const CONFIRM_DETAILS_MAX_HEIGHT_PX: f32 = 200.0;

pub(super) fn build_confirm_dialog(
    store: Store<WorkbenchStore>,
    confirm_ref: EntityRef<ConfirmDialog>,
) -> impl IntoView {
    let shell_store = store.shell();
    // The dialog draws its message as one paragraph, so what follows goes into its body. There
    // the details scroll, and the last paragraph, which says what will happen, stays in view.
    let split = move || {
        let text = shell_store.confirm_message().get();
        let (first, rest) = text.split_once("\n\n").unwrap_or((&text, ""));
        let (details, last) = rest.rsplit_once("\n\n").unwrap_or(("", rest));
        [first, details, last].map(str::to_owned)
    };
    let paragraph = move |index: usize| {
        let mut text = Text::new("");
        let layout = text.style.layout_mut();
        layout.white_space = WhiteSpaceSpec::PreWrap;
        layout.width = Some(LengthSpec::Fill);
        widget(text).value(move || split()[index].clone())
    };
    let details = when(
        move || !split()[1].is_empty(),
        move || {
            widget(
                ScrollView::new(ScrollAxes::Vertical)
                    .label("详细内容")
                    .with_layout(|layout| {
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.max_height = Some(LengthSpec::Px(CONFIRM_DETAILS_MAX_HEIGHT_PX));
                    }),
            )
            .children(paragraph(1))
        },
    );
    let last = when(move || !split()[2].is_empty(), move || paragraph(2));
    widget(ConfirmDialog::new("", "").danger(true).cancel_label("取消"))
        .entity_ref(confirm_ref)
        .open(move || shell_store.confirm_open().get())
        .bind(move |dialog| {
            dialog.title = Arc::from(shell_store.confirm_title().get());
            dialog.message = Arc::from(split()[0].as_str());
            dialog.confirm_label = Some(Arc::from(shell_store.confirm_action_label().get()));
            dialog.danger = shell_store.confirm_danger().get();
        })
        .body(widget(Stack::column(8.0).width(LengthSpec::Fill)).children((details, last)))
        .cancel(target_ids::bind_target(
            button("取消").kind(ButtonKind::Ghost),
            target_ids::CONFIRM_DIALOG_CANCEL,
        ))
        .confirm(target_ids::bind_target(
            button(move || shell_store.confirm_action_label().get()).kind(move || {
                if shell_store.confirm_danger().get() {
                    ButtonKind::Danger
                } else {
                    ButtonKind::Primary
                }
            }),
            target_ids::CONFIRM_DIALOG_CONFIRM,
        ))
        .on_cx(|_, intent: &ConfirmIntent, cx| match intent {
            ConfirmIntent::Confirm { .. } => {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ConfirmPendingAction));
            }
            ConfirmIntent::Cancel | ConfirmIntent::Secondary => {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::CancelPendingAction));
            }
        })
        .on_cx(move |_, toggled: &DialogToggled, cx| {
            if !toggled.open && shell_store.confirm_open().get_untracked() {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::CancelPendingAction));
            }
        })
}

pub(super) fn build_command_palette(palette_ref: EntityRef<CommandPalette>) -> impl IntoView {
    target_ids::bind_target(
        widget(
            CommandPalette::new("命令面板", Vec::<CommandPaletteItem>::new())
                .placeholder("搜索命令、项目、任务、模型或配置")
                .empty_label("没有匹配的命令")
                .filtered_items(true),
        )
        .entity_ref(palette_ref)
        .on_cx(|_, ev: &CommandPaletteEvent, cx| match ev {
            CommandPaletteEvent::Search(query) => {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::CommandPaletteSearch(
                    query.clone(),
                )));
            }
            CommandPaletteEvent::Select(action) => {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::CommandPaletteSelect(
                    action.clone(),
                )));
            }
            CommandPaletteEvent::Dismiss => {
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::CloseCommandPalette));
            }
            CommandPaletteEvent::Navigate(_) => {}
        }),
        target_ids::COMMAND_PALETTE,
    )
}

pub(super) fn build_browser_image_viewer(
    store: Store<WorkbenchStore>,
    image_viewer_ref: EntityRef<ImageViewer>,
) -> impl IntoView {
    let tools_store = store.tools();
    target_ids::bind_target(
        widget(ImageViewer::new(ImageViewerContent::None).close_label("关闭预览"))
            .entity_ref(image_viewer_ref)
            .bind(move |viewer| {
                let slot = tools_store.browser().browser_viewport_slot().get();
                let size = tools_store.browser().browser_viewport_size().get();
                let tabs = tools_store.browser().browser_tabs().get();
                let active_key = tools_store.browser().active_browser_tab_key().get();
                let active = tabs
                    .iter()
                    .find(|t| t.key == active_key)
                    .or_else(|| tabs.first());
                viewer.content = if slot.is_empty() {
                    ImageViewerContent::None
                } else {
                    ImageViewerContent::host_texture(slot.as_str())
                };
                viewer.intrinsic_size = size.map(|[w, h]| (w, h));
                viewer.name = active.map(|t| {
                    Arc::from(if t.title.trim().is_empty() {
                        "网页截图"
                    } else {
                        t.title.as_str()
                    })
                });
                viewer.metadata = active.and_then(|t| {
                    (!t.safe_url.trim().is_empty()).then(|| Arc::from(t.safe_url.as_str()))
                });
            })
            .on_cx(|_, ev: &ImageViewerEvent, cx| match ev {
                ImageViewerEvent::Close | ImageViewerEvent::Outside => {
                    cx.dispatch_program_all(DesktopMessage::from(
                        TerminalBrowserMsg::CloseBrowserImagePreview,
                    ));
                }
                ImageViewerEvent::Interaction
                | ImageViewerEvent::Previous
                | ImageViewerEvent::Next => {}
            }),
        target_ids::BROWSER_IMAGE_VIEWER,
    )
}

pub(super) fn build_markdown_image_viewer(
    store: Store<WorkbenchStore>,
    markdown_image_viewer_ref: EntityRef<ImageViewer>,
) -> impl IntoView {
    let conv_store = store.conversation();
    target_ids::bind_target(
        widget(ImageViewer::new(ImageViewerContent::None).close_label("关闭预览"))
            .entity_ref(markdown_image_viewer_ref)
            .bind(move |viewer| {
                let slot = conv_store.overlays().markdown_lightbox_slot().get();
                let size = conv_store.overlays().markdown_lightbox_size().get();
                let title = conv_store.overlays().markdown_lightbox_title().get();
                viewer.content = if slot.is_empty() {
                    ImageViewerContent::None
                } else {
                    ImageViewerContent::host_texture(slot.as_str())
                };
                viewer.intrinsic_size = size;
                viewer.name = Some(Arc::from(if title.trim().is_empty() {
                    "图片预览"
                } else {
                    title.as_str()
                }));
                viewer.metadata = None;
            })
            .on_cx(|_, ev: &ImageViewerEvent, cx| match ev {
                ImageViewerEvent::Close | ImageViewerEvent::Outside => {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ConversationMsg::CloseMarkdownLightbox,
                    ));
                }
                ImageViewerEvent::Interaction
                | ImageViewerEvent::Previous
                | ImageViewerEvent::Next => {}
            }),
        target_ids::MARKDOWN_IMAGE_VIEWER,
    )
}

pub(super) fn build_settings_editor_drawer(
    store: Store<WorkbenchStore>,
    settings_editor_drawer_ref: EntityRef<Drawer>,
) -> impl IntoView {
    target_ids::bind_target(
        widget(Drawer::new("编辑配置").side(DrawerSide::Right))
            .entity_ref(settings_editor_drawer_ref)
            .open(move || store.settings().active_editor().get() != SettingsEditor::None)
            .bind(move |drawer| {
                let title = crate::panels::settings::editor_drawer_title(store);
                if drawer.title.as_ref() != title {
                    drawer.title = Arc::from(title);
                }
            })
            .body(crate::panels::settings::build_settings_editor_body(store))
            .footer(crate::panels::settings::build_settings_editor_footer(store))
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open
                    && store.settings().active_editor().get_untracked() != SettingsEditor::None
                {
                    cx.dispatch_program_all(DesktopMessage::from(SettingsMsg::CloseEditor));
                }
            }),
        target_ids::SETTINGS_EDITOR_DRAWER,
    )
}
