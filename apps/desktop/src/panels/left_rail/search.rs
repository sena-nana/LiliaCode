//! What a search of the sidebar shows: buttons for the labels, and the messages that were found.

use std::sync::Arc;

use lilia_harness::{FoundMessage, FoundMessages};
use lilia_product::same_label;
use nana_ui::ButtonKind;
use nana_ui::runtime::view::{
    AnyView, ChipElExt, Computed, IntoView, Store, StorePath, computed, dynamic, each, signal,
    use_context, watch_effect, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, Chip, ControlSize, LengthSpec, ListItem, ListItemRole,
    PopoverAlignment, SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, TypeRole, space};
use nana_ui_core::{PaintColor, RichSpanStyle, RichTextBuilder, SemanticColor, ThemeAppearance};

use crate::messages::{DesktopMessage, ShellMsg};
use crate::panels::project_page::picker::{ChoiceList, build_picker, picker_popover};
use crate::store::{
    AwaitedMessage, ConversationStoreStoreFields, ShellStoreStoreFields, TagChoice,
    TimelineStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, labels_of,
};
use crate::target_ids::{self, bind_target};
use crate::theme::lilia_palette;
use crate::view::DesktopDispatcher;

/// Found messages a conversation lists before the rest is asked for, and how many come then.
const MESSAGE_LIMIT: usize = 2;
const MORE_MESSAGES: usize = 10;
const EXCERPT_LINES: u16 = 2;
/// So much that the match is on one of the lines in a narrow sidebar.
const CHARS_BEFORE_MATCH: usize = 13;
const CHARS_AFTER_MATCH: usize = 60;
const MARK_ALPHA: f32 = 0.18;

const TAG_CHARS: usize = 12;
const TAG_GAP_PX: f32 = 6.0;
/// What a button is wider than its text.
const TAG_PADDING_PX: f32 = 20.0;
const TAG_ROW_INSET_PX: f32 = 28.0;

fn shortened_tag(tag: &str) -> String {
    let mut rest = tag.chars();
    let start: String = rest.by_ref().take(TAG_CHARS).collect();
    match rest.next() {
        Some(_) => format!("{start}…"),
        None => start,
    }
}

/// Rather too wide than too narrow: only a full-width letter is as wide as its size.
fn tag_width(tag: &str) -> f32 {
    let size = ControlSize::Small.text_size();
    let text: f32 = shortened_tag(tag)
        .chars()
        .map(|letter| if letter.is_ascii() { 0.62 } else { 1.0 } * size)
        .sum();
    text + TAG_PADDING_PX + TAG_GAP_PX
}

/// How many of the tags have room in one row, next to a button for the others.
fn tags_that_fit(tags: &[String], width: f32) -> usize {
    let mut left = width - tags.iter().map(|tag| tag_width(tag)).sum::<f32>();
    if left >= 0.0 {
        return tags.len();
    }
    left = width - tag_width("更多…");
    tags.iter()
        .take_while(|tag| {
            left -= tag_width(tag);
            left >= 0.0
        })
        .count()
}

/// The chosen ones come first, so that none of them is out of sight.
fn offered_tags(store: Store<WorkbenchStore>) -> Vec<String> {
    let shell = store.shell();
    let archived = shell.archived_conversation_ids().get();
    let archived_projects = shell.archived_project_ids().get();
    let mut tags = shell.conversations().with(|rows| {
        labels_of(rows.iter().filter(|row| {
            !row.labels.is_empty()
                && !archived.contains(&row.id)
                && !archived_projects.contains(&row.project_id)
        }))
    });
    let chosen = shell.sidebar_tags().get();
    tags.retain(|tag| !chosen.iter().any(|one| same_label(one, tag)));
    chosen.into_iter().chain(tags).collect()
}

pub(super) fn build_tag_filter(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let dispatcher = use_context::<DesktopDispatcher>();
    let tags = computed(move || offered_tags(store));
    let fitting = computed(move || {
        let width = shell.sidebar_width_px().get() as f32 - TAG_ROW_INSET_PX;
        // A chosen one stays in view, if need be in a second row.
        let chosen = shell.sidebar_tags().with(Vec::len);
        tags.with(|tags| tags_that_fit(tags, width)).max(chosen)
    });
    let shown = computed(move || {
        let mut tags = tags.get();
        tags.truncate(fitting.get());
        tags
    });
    when(
        move || tags.with(|tags| !tags.is_empty()),
        move || {
            let buttons = each(shown, Clone::clone, move |tag| {
                let name = tag.clone();
                let target = target_ids::sidebar_tag_target_id(&tag);
                let chosen =
                    computed(move || shell.sidebar_tags().with(|tags| tags.contains(&name)));
                let chip = bind_target(
                    widget(
                        Chip::new(shortened_tag(&tag))
                            .size(ControlSize::Small)
                            .accessible_name(format!("按标签筛选：{tag}")),
                    )
                    .selected(move || chosen.get())
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(ShellMsg::ToggleSidebarTag(
                            tag.clone(),
                        )));
                    }),
                    target,
                );
                widget(Stack::row(0.0))
                    .bind(move |outline| {
                        let stack = Stack::row(0.0).radius(RadiusTier::Full);
                        *outline = if chosen.get() {
                            stack.border(SemanticColorRole::Accent, HAIRLINE)
                        } else {
                            stack.padding_xy(HAIRLINE, HAIRLINE)
                        };
                    })
                    .children(chip)
            });
            let dispatcher = dispatcher.clone();
            let more = when(
                move || tags.with(Vec::len) > fitting.get(),
                move || {
                    let dispatcher = dispatcher.clone();
                    build_picker(
                        widget(
                            picker_popover(PopoverAlignment::Start)
                                .compact_trigger(false)
                                .trigger("更多…")
                                .trigger_kind(ButtonKind::Subtle)
                                .accessible_name("更多标签"),
                        ),
                        target_ids::SIDEBAR_MORE_TAGS,
                        ChoiceList {
                            label: "标签",
                            search_label: "搜索标签",
                            search_target: target_ids::SIDEBAR_TAG_SEARCH,
                            nothing: "没有标签",
                            no_match: "没有符合条件的标签",
                            choice_target: target_ids::sidebar_tag_choice_target_id,
                            choices: move |search: &str| {
                                let search = search.trim().to_lowercase();
                                let chosen = shell.sidebar_tags().get();
                                let tags = tags.get().into_iter();
                                tags.filter(|tag| tag.to_lowercase().contains(&search))
                                    .map(|tag| TagChoice {
                                        chosen: chosen.contains(&tag),
                                        tag: Some(tag),
                                    })
                                    .collect()
                            },
                            choose: move |choice: &TagChoice| {
                                if let (Some(tag), Some(dispatcher)) = (&choice.tag, &dispatcher) {
                                    dispatcher
                                        .dispatch(ShellMsg::ToggleSidebarTag(tag.clone()).into());
                                }
                            },
                        },
                    )
                },
            );
            widget(
                Stack::bar(TAG_GAP_PX)
                    .wrap(true)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0))
                    .padding_step(SpacingStep::Xs, SpacingStep::Xs),
            )
            .children((buttons, more))
        },
    )
}

/// The messages of a conversation that were found, below its row.
pub(super) fn build_message_hits(
    store: Store<WorkbenchStore>,
    conversation_id: &str,
    indent: f32,
) -> impl IntoView {
    let shell = store.shell();
    let id = conversation_id.to_owned();
    let found = computed(move || {
        shell
            .sidebar_message_matches()
            .with(|hits| hits.found.get(&id).cloned())
    });
    let id = conversation_id.to_owned();
    when(
        move || found.with(Option::is_some),
        move || build_hits_of(store, &id, found, indent),
    )
}

fn build_hits_of(
    store: Store<WorkbenchStore>,
    conversation_id: &str,
    found: Computed<Option<FoundMessages>>,
    indent: f32,
) -> impl IntoView + use<> {
    let count =
        computed(move || found.with(|found| found.as_ref().map_or(0, FoundMessages::count)));
    let limit = signal(MESSAGE_LIMIT);
    let query = computed(move || {
        let hits = store.shell().sidebar_message_matches();
        hits.with(|hits| hits.query.clone())
    });
    let _start_over = watch_effect(move || {
        query.with(|_| ());
        limit.set_if_changed(MESSAGE_LIMIT);
    });
    let messages = computed(move || {
        let first =
            |found: &FoundMessages| found.first(limit.get(), CHARS_BEFORE_MATCH, CHARS_AFTER_MATCH);
        found.with(|found| found.as_ref().map(first).unwrap_or_default())
    });
    let id = conversation_id.to_owned();
    let more_target = target_ids::conversation_more_hits_target_id(conversation_id);
    let more = when(
        move || limit.get() < count.get(),
        move || {
            let button = bind_target(
                widget(
                    Button::new("")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .bind(move |button| {
                    let left = count.get().saturating_sub(limit.get());
                    button.label = format!("还有 {left} 条");
                })
                .on(move |_: &Activate| limit.update(|limit| *limit += MORE_MESSAGES)),
                more_target.clone(),
            );
            widget(Stack::row(0.0)).children(button)
        },
    );
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(move |layout| {
                layout.padding_left = Some(LengthSpec::Px(space::MD + indent));
            }),
    )
    .children((
        each(messages, Clone::clone, move |message| {
            build_hit(store, &id, message)
        }),
        more,
    ))
}

fn build_hit(
    store: Store<WorkbenchStore>,
    conversation_id: &str,
    message: FoundMessage,
) -> AnyView {
    let shell = store.shell();
    let timeline = store.conversation().timeline();
    let speaker = if message.from_user { "你" } else { "回复" };
    let excerpt = Arc::new(message.excerpt);
    let spoken = format!(
        "{speaker}：{}{}{}",
        excerpt.before, excerpt.found, excerpt.after
    );
    let mut item = ListItem::new(spoken)
        .role(ListItemRole::Button)
        .size(ControlSize::Small);
    item.auto_height = true;
    item.style = item.style.clone().radius(RadiusTier::Md);
    let text = dynamic(
        move || shell.theme_name().get(),
        move |theme| {
            let appearance = match theme.as_str() {
                "light" => ThemeAppearance::Light,
                _ => ThemeAppearance::Dark,
            };
            let (palette, _) = lilia_palette(appearance);
            let paint = |color: SemanticColor| PaintColor::from(color.as_rgba_array());
            let mut background = palette.warning;
            background.a = MARK_ALPHA;
            let content = RichTextBuilder::default()
                .push(speaker, RichSpanStyle::new().color(paint(palette.text)))
                .plain("\u{2003}")
                .plain(&excerpt.before)
                .push(
                    &excerpt.found,
                    RichSpanStyle::new()
                        .color(paint(palette.warning))
                        .background_color(paint(background)),
                )
                .plain(&excerpt.after)
                .build();
            let mut text = Text::new("")
                .content(content)
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted)
                .decorative();
            text.style.layout_mut().text_ext.line_clamp = Some(EXCERPT_LINES);
            widget(text)
        },
    );
    let (id, message_id) = (conversation_id.to_owned(), message.id);
    let target = target_ids::message_hit_target_id(&id, &message_id);
    let (own_id, own_message) = (id.clone(), message_id.clone());
    let is_open = computed(move || {
        shell
            .active_conversation_id()
            .with(|active| *active == own_id)
            && timeline.search_open().get()
            && timeline.search_match_ids().with(|matches| {
                matches.get(timeline.search_active_index().get()) == Some(&own_message)
            })
    });
    bind_target(
        widget(item)
            .bind(move |item| item.selected = is_open.get())
            .content(
                widget(
                    Stack::column(0.0)
                        .width(LengthSpec::Fill)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(text),
            )
            .on_cx(move |_, _: &Activate, cx| {
                let query = shell
                    .sidebar_message_matches()
                    .with(|hits| hits.query.clone());
                cx.dispatch_program_all(DesktopMessage::from(ShellMsg::OpenMessage(
                    AwaitedMessage {
                        conversation_id: id.clone(),
                        message_id: message_id.clone(),
                        query,
                    },
                )));
            }),
        target,
    )
    .into_any()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_that_have_no_room_leave_some_for_the_button_to_the_others() {
        let tags: Vec<String> = ["存储", "调研", "待跟进", "发布"].map(String::from).into();
        let all: f32 = tags.iter().map(|tag| tag_width(tag)).sum();
        assert_eq!(tags_that_fit(&tags, all), 4);
        let fitting = tags_that_fit(&tags, all - 1.0);
        assert!(fitting < 4);
        let used: f32 = tags[..fitting].iter().map(|tag| tag_width(tag)).sum();
        assert!(used + tag_width("更多…") <= all - 1.0);
        assert_eq!(tags_that_fit(&tags, 0.0), 0);
        assert_eq!(tags_that_fit(&[], 0.0), 0);
    }
}
