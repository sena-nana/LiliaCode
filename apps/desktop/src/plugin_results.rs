//! Which results of a conversation the interfaces of plugins lay out, and how.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use lilia_contracts::{ShownResult, TimelineProjectionEvent, UiPanel, visible_lines};
use lilia_harness::{ActiveInterface, AgentMessage, AgentRole, LiliaTrajectoryView};

/// Results before the last ones stay ordinary, so that a long conversation opens quickly.
const MAX_CARDS: usize = 200;
/// Enough for the conversations of a few windows.
const MAX_KEPT_LAYOUTS: usize = 3 * MAX_CARDS;
/// Of an original result.
const MAX_ORIGINAL_CHARS: usize = 8_000;
const MAX_ORIGINAL_LINES: usize = 200;

/// The interfaces that are switched on.
pub type ActiveInterfaces = Arc<Vec<ActiveInterface>>;

/// One of the panels, by plugin and panel.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PanelKey {
    pub plugin_id: String,
    pub panel_id: String,
}

impl PanelKey {
    pub fn parse(text: &str) -> Option<Self> {
        let (plugin_id, panel_id) = text.split_once('/')?;
        Some(Self {
            plugin_id: plugin_id.to_owned(),
            panel_id: panel_id.to_owned(),
        })
    }

    pub fn text(&self) -> String {
        format!("{}/{}", self.plugin_id, self.panel_id)
    }

    pub fn find<'a>(
        &self,
        interfaces: &'a [ActiveInterface],
    ) -> Option<(&'a ActiveInterface, &'a UiPanel)> {
        let plugin = interfaces
            .iter()
            .find(|it| it.plugin_id == self.plugin_id)?;
        let panel = plugin.ui.panels.iter().find(|it| it.id == self.panel_id)?;
        Some((plugin, panel))
    }
}

/// The start of a result as the tool gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalResult {
    pub lines: Vec<String>,
    pub is_cut: bool,
}

/// A step of the timeline that is shown as a card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCard {
    pub plugin_id: String,
    pub plugin_name: String,
    pub shown: ShownResult,
    pub original: OriginalResult,
    pub panel: Option<PanelKey>,
}

/// The rows of a timeline that are cards.
pub type PluginCards = HashMap<String, Arc<PluginCard>>;

/// What a panel shows of the conversation beside it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelResult {
    pub last: Option<Arc<PanelLayout>>,
    /// The tool was called again since, without success.
    pub failed_since: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelLayout {
    /// The row of the timeline it is from.
    pub row: String,
    pub at_ms: Option<i64>,
    /// `None` if the result cannot be laid out.
    pub shown: Option<ShownResult>,
    pub original: OriginalResult,
}

/// A finished call of a tool.
struct Outcome<'a> {
    row: &'a str,
    tool: &'a str,
    result: &'a str,
    failed: bool,
    sequence: u64,
}

/// Lays out results and keeps what it laid out, because a conversation is projected again with
/// everything that happens in it. A recorded result does not change.
#[derive(Default)]
pub struct PluginLayouts {
    interfaces: ActiveInterfaces,
    cards: Kept<PluginCard>,
    panels: Kept<PanelLayout>,
}

/// The session, the row and, for a panel, which one.
type LayoutKey = (String, String, Option<PanelKey>);

struct Kept<T> {
    layouts: HashMap<LayoutKey, Option<Arc<T>>>,
    order: VecDeque<LayoutKey>,
}

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self {
            layouts: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<T> Kept<T> {
    fn get(&mut self, key: LayoutKey, make: impl FnOnce() -> Option<T>) -> Option<Arc<T>> {
        if let Some(kept) = self.layouts.get(&key) {
            return kept.clone();
        }
        if self.order.len() >= MAX_KEPT_LAYOUTS
            && let Some(oldest) = self.order.pop_front()
        {
            self.layouts.remove(&oldest);
        }
        let made = make().map(Arc::new);
        self.order.push_back(key.clone());
        self.layouts.insert(key, made.clone());
        made
    }
}

impl PluginLayouts {
    pub fn interfaces(&self) -> &ActiveInterfaces {
        &self.interfaces
    }

    /// Returns whether there was a change.
    pub fn set_interfaces(&mut self, interfaces: Vec<ActiveInterface>) -> bool {
        if *self.interfaces == interfaces {
            return false;
        }
        *self = Self {
            interfaces: Arc::new(interfaces),
            ..Self::default()
        };
        true
    }

    /// The cards of a conversation, and what `panel` shows of it.
    pub fn lay_out(
        &mut self,
        messages: &[AgentMessage],
        trajectory: Option<&LiliaTrajectoryView>,
        events: &[TimelineProjectionEvent],
        panel: Option<&PanelKey>,
    ) -> (PluginCards, PanelResult) {
        let interfaces = self.interfaces.clone();
        let panel = panel.and_then(|key| Some((key, key.find(&interfaces)?.1)));
        let card_tools = interfaces
            .iter()
            .flat_map(|plugin| plugin.ui.cards.iter().map(move |card| (plugin, card)));
        let card_tools: HashMap<&str, _> = card_tools
            .map(|(plugin, card)| (card.tool.as_str(), (plugin, card)))
            .collect();
        let mut tools: HashSet<&str> = card_tools.keys().copied().collect();
        tools.extend(panel.map(|(_, panel)| panel.tool.as_str()));
        let mut cards = PluginCards::new();
        let mut in_panel = PanelResult::default();
        let (Some(trajectory), false) = (trajectory, tools.is_empty()) else {
            return (cards, in_panel);
        };

        let session = trajectory.session_id.as_str();
        let of_row = |outcome: &Outcome<'_>| (session.to_owned(), outcome.row.to_owned());
        for (place, outcome) in latest_outcomes(messages, events, &tools).iter().enumerate() {
            if let Some((key, panel)) = panel
                && panel.tool == outcome.tool
                && in_panel.last.is_none()
            {
                if outcome.failed {
                    in_panel.failed_since = true;
                } else {
                    let (session, row) = of_row(outcome);
                    let key = (session, row, Some(key.clone()));
                    in_panel.last = self.panels.get(key, || {
                        Some(PanelLayout {
                            row: outcome.row.to_owned(),
                            at_ms: recorded_at(trajectory, outcome.sequence),
                            shown: panel.shown(outcome.result),
                            original: original(outcome.result),
                        })
                    });
                }
            }
            if place >= MAX_CARDS || outcome.failed {
                continue;
            }
            let Some((plugin, card)) = card_tools.get(outcome.tool) else {
                continue;
            };
            let (session, row) = of_row(outcome);
            let laid_out = self.cards.get((session, row, None), || {
                Some(PluginCard {
                    shown: card.shown(outcome.result)?,
                    original: original(outcome.result),
                    plugin_id: plugin.plugin_id.clone(),
                    plugin_name: plugin.name.clone(),
                    panel: panel_beside(plugin, outcome.tool),
                })
            });
            if let Some(card) = laid_out {
                cards.insert(outcome.row.to_owned(), card);
            }
        }
        (cards, in_panel)
    }
}

/// The panel for results of `tool`, or else the plugin's first one.
fn panel_beside(plugin: &ActiveInterface, tool: &str) -> Option<PanelKey> {
    let panels = &plugin.ui.panels;
    let own = panels.iter().find(|panel| panel.tool == tool);
    own.or(panels.first()).map(|panel| PanelKey {
        plugin_id: plugin.plugin_id.clone(),
        panel_id: panel.id.clone(),
    })
}

/// The finished calls of `tools`, the last one first. The log has the results only as messages, which
/// do not say when they came. The ids of calls may repeat in another turn, and compaction removes the
/// first messages, so both are followed from the end.
fn latest_outcomes<'a>(
    messages: &'a [AgentMessage],
    events: &'a [TimelineProjectionEvent],
    tools: &HashSet<&str>,
) -> Vec<Outcome<'a>> {
    let mut results: HashMap<&str, Vec<&AgentMessage>> = HashMap::new();
    for message in messages {
        if message.role == AgentRole::Tool
            && let Some(call) = metadata(message, "call_id").and_then(|id| id.as_str())
        {
            results.entry(call).or_default().push(message);
        }
    }
    let mut outcomes = Vec::new();
    for event in events.iter().rev() {
        let text = |name: &str| event.payload.get(name).and_then(|value| value.as_str());
        let (Some(call), Some(tool)) = (text("callId"), text("toolName")) else {
            continue;
        };
        if event.status == "running" {
            continue;
        }
        let Some(message) = results.get_mut(call).and_then(Vec::pop) else {
            continue;
        };
        if !tools.contains(tool) || message.name.as_deref() != Some(tool) {
            continue;
        }
        outcomes.push(Outcome {
            row: event.id.as_str(),
            tool,
            result: &message.content,
            failed: metadata(message, "is_error").and_then(|it| it.as_bool()) != Some(false),
            sequence: event.sequence,
        });
    }
    outcomes
}

fn metadata<'a>(message: &'a AgentMessage, name: &str) -> Option<&'a serde_json::Value> {
    message.metadata.as_ref()?.get(name)
}

fn recorded_at(trajectory: &LiliaTrajectoryView, sequence: u64) -> Option<i64> {
    let mut items = trajectory.groups.iter().flat_map(|group| &group.items);
    let item = items.find(|item| item.sequence == Some(sequence))?;
    item.timestamp_unix_ms?.try_into().ok()
}

fn original(result: &str) -> OriginalResult {
    let end = result.char_indices().nth(MAX_ORIGINAL_CHARS);
    let kept = visible_lines(&result[..end.map_or(result.len(), |(end, _)| end)]);
    let mut lines = kept.lines().map(str::to_owned);
    let shown = lines.by_ref().take(MAX_ORIGINAL_LINES).collect();
    OriginalResult {
        lines: shown,
        is_cut: end.is_some() || lines.next().is_some(),
    }
}
