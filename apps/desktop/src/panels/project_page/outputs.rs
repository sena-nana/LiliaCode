//! What a task or a conversation left behind, in the right panel.

use std::collections::HashMap;
use std::path::PathBuf;

use lilia_harness::{OutputOrigin, OutputTest, TaskOutputs};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, El, IntoView, Store, StorePath, button, computed, dynamic, each, on_cleanup,
    use_context, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, Button, ControlSize, LengthSpec, PopoverAlignment,
    PopoverPlacement, SemanticColorRole, SizeChanged, Stack, Text,
};
use nana_ui::theme::{HAIRLINE, TextWeight, TypeRole};

use super::detail::with_ago;
use super::parts::{column, detail_frame, detail_top, hint, row, section_heading};
use super::run_detail::glyph;
use super::{SIDE_BY_SIDE_MIN_WIDTH_PX, relative_time, send};
use crate::messages::OutputsMsg;
use crate::panels::truncating_text;
use crate::store::{
    Answer, OUTPUTS_AT_FIRST, OutputAct, OutputGroup, OutputsStoreStoreFields, ReadState,
    ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, close_outputs, shown_task,
    test_result_text, wanted_outputs,
};
use crate::target_ids::{self, bind_target};
use crate::view::DesktopDispatcher;

const WIDTH_PX: f32 = 420.0;
const ROW_HEIGHT_PX: f32 = 48.0;
const ICON_PX: f32 = 16.0;
/// What fits into a row. The end of a path says more than its start.
const PATH_CHARS: usize = 34;

/// `stage` with the panel beside it, or over it where there is no room for both.
pub(in crate::panels) fn beside_outputs(
    store: Store<WorkbenchStore>,
    stage: impl IntoView,
) -> impl IntoView {
    let outputs = store.outputs();
    let is_open = computed(move || {
        outputs.beside_conversation().get()
            && !store.shell().active_conversation_id().get().is_empty()
    });
    let fill = || {
        Stack::fill_column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0))
    };
    let aside = when(
        move || is_open.get(),
        move || {
            widget(
                Stack::column(0.0)
                    .surface(SemanticColorRole::Background)
                    .border(SemanticColorRole::BorderSoft, 0.0)
                    .with_layout(|layout| {
                        layout.height = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.min_height = Some(LengthSpec::Px(0.0));
                    }),
            )
            .bind(move |aside| {
                let covers = outputs.covers().get();
                let layout = aside.layout_mut();
                layout.width = Some(if covers {
                    LengthSpec::Fill
                } else {
                    LengthSpec::Px(WIDTH_PX)
                });
                layout.flex_shrink = Some(if covers { 1.0 } else { 0.0 });
                layout.border_sides.left_width = (!covers).then_some(HAIRLINE);
            })
            .children(build_outputs(store))
        },
    );
    // It stays mounted under the panel, so that nothing of it is lost.
    let stage = widget(fill())
        .visible(move || !(is_open.get() && outputs.covers().get()))
        .children(stage);
    widget(Stack::fill_row(0.0).with_layout(|layout| {
        layout.width = Some(LengthSpec::Fill);
        layout.height = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.min_height = Some(LengthSpec::Px(0.0));
        layout.flex_grow = Some(1.0);
    }))
    .on(move |size: &SizeChanged| note_width(store, size.width))
    .children((stage, aside))
}

pub(super) fn note_width(store: Store<WorkbenchStore>, width: f32) {
    let covers = store.outputs().covers();
    let is_narrow = width < SIDE_BY_SIDE_MIN_WIDTH_PX;
    if covers.get_untracked() != is_narrow {
        covers.set(is_narrow);
    }
}

/// The panel in place of the detail of a task.
pub(super) fn build_outputs_of_task(store: Store<WorkbenchStore>, task: &str) -> impl IntoView {
    if let Some(dispatcher) = use_context::<DesktopDispatcher>() {
        let task = task.to_owned();
        on_cleanup(move || dispatcher.dispatch(OutputsMsg::LeftTask(task.clone()).into()));
    }
    build_outputs(store)
}

fn build_outputs(store: Store<WorkbenchStore>) -> impl IntoView {
    let outputs = store.outputs();
    let wanted = computed(move || wanted_outputs(store));
    let shown: Computed<Option<TaskOutputs>> = computed(move || {
        let wanted = wanted.get()?;
        outputs.answer().with(|answer| {
            let answer = answer.as_ref().filter(|answer| answer.of == wanted)?;
            answer.found.clone()
        })
    });
    let state = computed(move || {
        let Some(wanted) = wanted.get() else {
            return ReadState::Reading;
        };
        outputs
            .answer()
            .with(|answer| Answer::state(answer.as_ref(), &wanted))
    });
    let task = computed(move || shown.with(|shown| shown.as_ref()?.task.clone()));
    let subject = move || {
        let task = task.get();
        let task = task.map(|id| shown_task(store, id.as_str()).map(|task| task.title));
        shown.with(|shown| {
            let title = shown.as_ref().map(|shown| shown.title.as_str());
            match &task {
                Some(Some(live)) => format!("任务：{live}"),
                Some(None) => format!("任务：{}", title.unwrap_or_default()),
                None => title.map_or_else(String::new, |title| format!("会话：{title}")),
            }
        })
    };
    let subject = widget(row(0.0).shrink(1.0)).children(
        widget(hint().truncating())
            .flex_shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
            .value(subject),
    );
    let content = dynamic(
        move || state.get(),
        move |state| match state {
            ReadState::Reading => quiet("正在读取…").into_any(),
            ReadState::Failed => unread_note(String::from("产物没有读取成功")).into_any(),
            ReadState::Known => build_groups(store, shown).into_any(),
        },
    );
    detail_frame(
        "产物",
        detail_top(subject, (), move |_| close_outputs(store)),
        (
            bind_target(
                widget(
                    Text::new("产物")
                        .role(TypeRole::Section)
                        .weight(TextWeight::Semibold)
                        .nowrap(true),
                ),
                target_ids::OUTPUTS_TITLE,
            ),
            content,
        ),
    )
}

fn quiet(text: &'static str) -> impl IntoView {
    widget(Text::new(text).color(SemanticColorRole::Muted))
}

fn unread_note(text: String) -> impl IntoView {
    widget(row(8.0)).children((
        truncating_text(text),
        widget(Stack::spacer()),
        bind_target(
            outlined("再试一次").on_cx(|_, _: &Activate, cx| send(cx, OutputsMsg::Refresh)),
            target_ids::OUTPUTS_RETRY,
        ),
    ))
}

fn outlined(label: &'static str) -> El<Button> {
    let mut button = Button::new(label)
        .kind(ButtonKind::Subtle)
        .size(ControlSize::Small);
    button.style = button
        .style
        .clone()
        .border(SemanticColorRole::Border, HAIRLINE);
    widget(button).flex_shrink(0.0)
}

fn more_menu() -> ActionMenu {
    ActionMenu::new()
        .trigger_icon(tabler::DOTS, "更多操作")
        .trigger_kind(ButtonKind::Ghost)
        .compact_trigger(true)
        .placement(PopoverPlacement::Bottom)
        .alignment(PopoverAlignment::End)
}

/// One row of the panel.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Line {
    /// Tells it from the others of its group.
    key: String,
    is_picture: bool,
    name: String,
    /// Said in its second line, before the time.
    says: Option<String>,
    directory: Option<String>,
    is_missing: bool,
    /// `None` where the names of the group already tell the rows apart.
    conversation: Option<String>,
    origin: OutputOrigin,
    open: Option<Open>,
    quote: Option<OutputAct>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Open {
    File(PathBuf),
    Screenshot { location: PathBuf, title: String },
}

fn build_groups(
    store: Store<WorkbenchStore>,
    shown: Computed<Option<TaskOutputs>>,
) -> impl IntoView {
    let group = move |group, name, lines: fn(&TaskOutputs) -> Vec<Line>| {
        let lines = computed(move || {
            let mut lines = shown.with(|shown| shown.as_ref().map(lines).unwrap_or_default());
            tell_apart(&mut lines);
            lines
        });
        build_group(store, group, name, lines)
    };
    let unreadable = move || shown.with(|shown| shown.as_ref().map_or(0, |shown| shown.unreadable));
    let is_empty = move || {
        let is_empty = |shown: &TaskOutputs| shown.count() == 0 && shown.unreadable == 0;
        shown.with(|shown| shown.as_ref().is_none_or(is_empty))
    };
    widget(column(16.0)).children((
        dynamic(unreadable, |&count| {
            (count > 0).then(|| unread_note(format!("有 {count} 个会话没有读取成功")))
        }),
        when(is_empty, || quiet("还没有产物")),
        group(OutputGroup::Files, "文件", file_lines),
        group(OutputGroup::Screenshots, "截图", screenshot_lines),
        group(OutputGroup::Tests, "测试", test_lines),
    ))
}

fn file_lines(outputs: &TaskOutputs) -> Vec<Line> {
    let lines = outputs.files.iter().map(|file| Line {
        key: file.location.display().to_string(),
        is_picture: is_image(&file.path),
        name: end_of_path(&file.path),
        says: Some(String::from(match (file.is_missing, file.is_new) {
            (true, _) => "文件已不在",
            (false, true) => "新建",
            (false, false) => "修改",
        })),
        directory: None,
        is_missing: file.is_missing,
        conversation: None,
        origin: file.origin.clone(),
        open: (!file.is_missing).then(|| Open::File(file.location.clone())),
        quote: (!file.is_missing).then(|| OutputAct::QuoteFile(file.location.clone())),
    });
    lines.collect()
}

fn screenshot_lines(outputs: &TaskOutputs) -> Vec<Line> {
    let lines = outputs.screenshots.iter().map(|shot| {
        let location = &shot.location;
        let title = match shot.title.as_str() {
            "" => String::from("网页截图"),
            title => title.to_owned(),
        };
        Line {
            key: shot.reference.clone(),
            is_picture: true,
            name: title.clone(),
            says: shot.is_missing.then(|| String::from("截图已清理")),
            directory: None,
            is_missing: shot.is_missing,
            conversation: None,
            origin: shot.origin.clone(),
            open: (!shot.is_missing).then(|| Open::Screenshot {
                location: location.clone(),
                title,
            }),
            quote: (!shot.is_missing).then(|| OutputAct::QuoteScreenshot(location.clone())),
        }
    });
    lines.collect()
}

fn test_lines(outputs: &TaskOutputs) -> Vec<Line> {
    let lines = outputs.tests.iter().map(|test| {
        let OutputTest {
            check,
            directory,
            origin,
        } = test;
        let result = test_result_text(check);
        let place = directory.as_deref().unwrap_or_default();
        let conversation = origin.conversation_id.as_str();
        Line {
            key: format!("{conversation}:{place}:{}", check.command),
            is_picture: false,
            name: check.command.clone(),
            directory: directory.as_deref().map(end_of_path),
            is_missing: false,
            conversation: None,
            origin: origin.clone(),
            open: None,
            quote: Some(OutputAct::QuoteTest(match place {
                "" => format!("{}\n{result}", check.command),
                place => format!("{}\n{place}\n{result}", check.command),
            })),
            says: Some(result),
        }
    });
    lines.collect()
}

fn is_image(path: &str) -> bool {
    let extension = path.rsplit_once('.').map(|(_, extension)| extension);
    extension.is_some_and(|extension| {
        ["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp"]
            .iter()
            .any(|image| extension.eq_ignore_ascii_case(image))
    })
}

fn end_of_path(path: &str) -> String {
    let mut from = 0;
    while path[from..].chars().count() > PATH_CHARS
        && let Some(next) = path[from..].find('/')
    {
        from += next + 1;
    }
    if from == 0 {
        path.to_owned()
    } else {
        format!("…/{}", &path[from..])
    }
}

fn tell_apart(lines: &mut [Line]) {
    let name_of = |line: &Line| (line.name.clone(), line.directory.clone());
    let mut names = HashMap::<_, usize>::new();
    for line in &*lines {
        *names.entry(name_of(line)).or_default() += 1;
    }
    for line in lines {
        if names[&name_of(line)] > 1 {
            line.conversation = Some(line.origin.conversation_title.clone());
        }
    }
}

fn build_group(
    store: Store<WorkbenchStore>,
    group: OutputGroup,
    name: &'static str,
    lines: Computed<Vec<Line>>,
) -> impl IntoView {
    let count = computed(move || lines.with(Vec::len));
    let whole = store.outputs().whole_groups();
    let listed = computed(move || {
        let mut lines = lines.get();
        if !whole.with(|whole| whole.contains(&group)) {
            lines.truncate(OUTPUTS_AT_FIRST);
        }
        lines
    });
    let rest = move || {
        let count = count.get();
        (listed.with(Vec::len) < count).then_some(count)
    };
    when(
        move || count.get() > 0,
        move || {
            widget(column(0.0)).children((
                section_heading(move || format!("{name} · {}", count.get())),
                each(listed, Clone::clone, move |line| build_line(group, line)),
                dynamic(rest, move |count| {
                    count.map(|count| {
                        let label = format!("显示全部 {count} 项");
                        bind_target(
                            button(label).kind(ButtonKind::Ghost).on_cx(
                                move |_, _: &Activate, cx| {
                                    send(cx, OutputsMsg::ShowWhole(group));
                                },
                            ),
                            target_ids::outputs_whole_target_id(group),
                        )
                    })
                }),
            ))
        },
    )
}

fn build_line(group: OutputGroup, line: Line) -> impl IntoView {
    let Line {
        key,
        is_picture,
        name,
        says,
        directory,
        is_missing,
        conversation,
        origin,
        open,
        quote,
    } = line;
    let time = (!is_missing && origin.at_ms > 0).then(|| with_ago(relative_time(origin.at_ms)));
    let second = [says, directory, time, conversation];
    let second = second.into_iter().flatten().collect::<Vec<_>>().join(" · ");
    let texts = widget(
        Stack::column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .width(LengthSpec::Px(0.0))
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new(name)
                .color(if is_missing {
                    SemanticColorRole::Muted
                } else {
                    SemanticColorRole::Text
                })
                .truncating(),
        ),
        widget(
            hint()
                .color(if is_missing {
                    SemanticColorRole::Warning
                } else {
                    SemanticColorRole::Muted
                })
                .truncating(),
        )
        .value(second),
    ));
    let open = open.map(|open| {
        bind_target(
            outlined("打开").on_cx({
                let conversation_id = origin.conversation_id.as_str().to_owned();
                move |_, _: &Activate, cx| {
                    let message = match open.clone() {
                        Open::File(location) => OutputsMsg::Act {
                            conversation_id: conversation_id.clone(),
                            act: OutputAct::OpenFile(location),
                        },
                        Open::Screenshot { location, title } => {
                            OutputsMsg::OpenScreenshot { location, title }
                        }
                    };
                    send(cx, message);
                }
            }),
            target_ids::output_target_id(group, &key, "open"),
        )
    });
    let step = origin.step.map(OutputAct::ShowStep);
    let acts = [
        (step, "查看步骤", tabler::MESSAGE, "step"),
        (quote, "引用到输入框", tabler::LINK, "quote"),
    ];
    let acts = acts.map(|(act, label, icon, name)| act.map(|act| (act, label, icon, name)));
    let conversation_id = origin.conversation_id;
    let menu = acts.iter().any(Option::is_some).then(|| {
        let target = target_ids::output_target_id(group, &key, "menu");
        bind_target(
            widget(more_menu()).with(move |menu| {
                for (act, label, icon, name) in acts.into_iter().flatten() {
                    let conversation_id = conversation_id.as_str().to_owned();
                    menu.add(bind_target(
                        widget(ActionMenuItem::new(label).leading(icon)).on_cx(
                            move |_, _: &Activate, cx| {
                                let (conversation_id, act) = (conversation_id.clone(), act.clone());
                                send(
                                    cx,
                                    OutputsMsg::Act {
                                        conversation_id,
                                        act,
                                    },
                                );
                            },
                        ),
                        target_ids::output_target_id(group, &key, name),
                    ));
                }
            }),
            target,
        )
    });
    let icon = match group {
        OutputGroup::Tests => tabler::CHECKLIST,
        _ if is_picture => tabler::PHOTO,
        _ => tabler::FILE_TEXT,
    };
    widget(row(10.0).with_layout(|layout| {
        layout.min_height = Some(LengthSpec::Px(ROW_HEIGHT_PX));
    }))
    .children((
        glyph(icon, ICON_PX, SemanticColorRole::Muted),
        texts,
        open,
        menu,
    ))
}
