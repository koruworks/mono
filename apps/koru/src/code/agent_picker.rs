// SPDX-License-Identifier: MPL-2.0

//! Floating **Agent & Model** picker popover for Koru Code, matching the
//! composer's model picker in `koru-ai-ui`:
//! - Left `44px` agent rail wearing each agent's vector brand mark
//!   (`koru_ai_ui::provider_mark`).
//! - Right column with `Search models…` input + refresh button (`↻`) and a
//!   scrollable list of **Default** plus the agent's discovered models (or
//!   cross-agent search results grouped by agent when a query is entered).
//! - Drawn through `scene::floating_panel_scope` so every primitive nests
//!   inside the popover surface in the F12 inspector.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;

use koru_ai_core::{AGENT_DEFAULT_MODEL, ReasoningChoice, ReasoningControl, ReasoningLevel};
#[cfg(not(test))]
use koru_ai_core::AiProviderId;
use koru_ai_wire::AgentModelView;
use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use koru_draw::{brand, icons, inspect, scene, theme};
use koru_i18n::{Key as I18nKey, Lang, t};
use koru_ui::text_input::{InputStyle, TextInput};
use koru_workspace_host::app::Wake;
use vello::Scene;
use vello::kurbo::{Affine, RoundedRect};
use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::CursorIcon;

use crate::code::dialog::AgentOption;

const POPOVER_W: f32 = 360.0;
const RAIL_W: f32 = 44.0;
const RAIL_BTN: f32 = 32.0;
const RAIL_GAP: f32 = 6.0;
const SEARCH_H: f32 = 32.0;
const ROW_H: f32 = 30.0;
const VISIBLE_ROWS: usize = 7;
const PAD: f32 = 8.0;
const FOOTER_TOP_PAD: f32 = 10.0;
const FOOTER_BOTTOM_PAD: f32 = 10.0;
const FOOTER_ROW_GAP: f32 = 8.0;
const STRIP_H: f32 = 28.0;
const PILL_H: f32 = 26.0;
const PILL_GAP: f32 = 6.0;
/// Phosphor's `ph-lightning`, matching `koru-ai-ui/src/model_picker/elements.rs`.
const LIGHTNING: char = '\u{E2DE}';

/// A concrete `(agent, model, effort, fast)` selection returned when the user
/// picks a model or toggles Effort / Fast / Context in the popover footer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentModelChoice {
    pub agent_index: usize,
    pub agent_id: String,
    pub model_id: String,
    pub model_label: String,
    pub reasoning: ReasoningChoice,
    pub fast: Option<bool>,
}

#[derive(Clone, Debug)]
enum ListItem {
    Heading {
        agent_id: String,
        label: String,
    },
    Model {
        agent_index: usize,
        agent_id: String,
        model_id: String,
        label: String,
    },
    Note(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PopoverHover {
    Rail(usize),
    Search,
    Refresh,
    Row(usize),
    Effort(usize),
    Fast,
    Context,
}

#[derive(Clone, Debug)]
struct FooterTarget {
    agent_index: usize,
    agent_id: String,
    model_id: String,
    model_label: String,
    base_model_id: String,
    reasoning_control: Option<ReasoningControl>,
    reasoning_choice: ReasoningChoice,
    fast_default: Option<bool>,
    fast_choice: Option<bool>,
    context_id: Option<String>,
    context_tokens: Option<u32>,
    context_on: bool,
}

/// Local API scopes required by Koru Code's AI gateway calls (matching `koru-ai-ui`).
#[cfg(not(test))]
pub const AI_GATEWAY_SCOPES: &[&str] = &[
    "ai.chat",
    "ai.manage_providers",
    "ai.read_usage",
    "store.read_documents",
    "store.edit_documents",
    "store.manage_workspaces",
];

/// Open a scoped local API client for Koru AI operations (model discovery, chat
/// creation, and initial turn submission). Mirrors `koru_ai_ui::reader::connect_client`.
#[cfg(not(test))]
pub fn connect_ai_gateway_client()
-> Result<koru_api_client::Client, koru_store_core::errors::Error> {
    let root = koru_workspace_host::cli::root_from_args();
    match root.as_deref() {
        Some(r) => koru_api_client::Client::open_at_with_scopes(
            koru_channel::segment(),
            r,
            AI_GATEWAY_SCOPES,
        ),
        None => {
            koru_api_client::Client::ensure_with_scopes(koru_channel::segment(), AI_GATEWAY_SCOPES)
        }
    }
}

#[cfg(not(test))]
const AGENT_MODELS_LISTING: &str = "agent_models_listing";
#[cfg(not(test))]
const LISTING_ASKS: usize = 4;

#[derive(Clone, Debug)]
#[cfg_attr(test, allow(dead_code))]
enum AgentModelsState {
    Listed(Vec<AgentModelView>),
    Pending,
    Failed,
}

struct ModelsReply {
    agent_id: String,
    state: AgentModelsState,
}

/// Interactive floating popover for choosing a coding agent and model.
pub struct AgentModelPopover {
    open: bool,
    /// Which agent is highlighted on the left rail while browsing.
    rail_index: usize,
    models_by_agent: HashMap<String, AgentModelsState>,
    loading_agents: HashSet<String>,
    query_input: Option<TextInput>,
    scroll: f32,
    highlight: Option<usize>,
    panel_rect: Rect,
    rail_rects: Vec<Rect>,
    search_rect: Rect,
    search_input_rect: Rect,
    refresh_rect: Rect,
    list_rect: Rect,
    effort_rects: Vec<(ReasoningChoice, Rect)>,
    fast_rect: Option<Rect>,
    context_rect: Option<Rect>,
    footer_target: Option<FooterTarget>,
    items: Vec<ListItem>,
    hover: Option<PopoverHover>,
    pointer: (f32, f32),
    tx: mpsc::Sender<ModelsReply>,
    rx: mpsc::Receiver<ModelsReply>,
    wake: Option<winit::event_loop::EventLoopProxy<Wake>>,
}

impl Default for AgentModelPopover {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        let z = Rect::new(0.0, 0.0, 0.0, 0.0);
        Self {
            open: false,
            rail_index: 0,
            models_by_agent: HashMap::new(),
            loading_agents: HashSet::new(),
            query_input: None,
            scroll: 0.0,
            highlight: None,
            panel_rect: z,
            rail_rects: Vec::new(),
            search_rect: z,
            search_input_rect: z,
            refresh_rect: z,
            list_rect: z,
            effort_rects: Vec::new(),
            fast_rect: None,
            context_rect: None,
            footer_target: None,
            items: Vec::new(),
            hover: None,
            pointer: (0.0, 0.0),
            tx,
            rx,
            wake: None,
        }
    }
}

impl AgentModelPopover {
    pub fn set_wake(&mut self, wake: Option<winit::event_loop::EventLoopProxy<Wake>>) {
        self.wake = wake;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) {
        self.open = false;
        self.hover = None;
        self.highlight = None;
    }

    pub fn open_for(
        &mut self,
        engine: &mut TextEngine,
        agents: &[AgentOption],
        selected_agent: usize,
    ) {
        self.open = true;
        self.rail_index = selected_agent.min(agents.len().saturating_sub(1));
        self.scroll = 0.0;
        self.highlight = None;
        self.hover = None;
        let input = self
            .query_input
            .get_or_insert_with(|| TextInput::new(engine, theme::role::ui()));
        input.set_text(engine, "");

        // Fetch models for the active agent first, then prefetch other ready agents.
        if let Some(active) = agents.get(self.rail_index) {
            self.request_models(&active.id, false);
        }
        for agent in agents {
            if agent.ready {
                self.request_models(&agent.id, false);
            }
        }
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(reply) = self.rx.try_recv() {
            self.loading_agents.remove(&reply.agent_id);
            self.models_by_agent.insert(reply.agent_id, reply.state);
            changed = true;
        }
        changed
    }

    fn request_models(&mut self, agent_id: &str, force_refresh: bool) {
        if !force_refresh
            && matches!(
                self.models_by_agent.get(agent_id),
                Some(AgentModelsState::Listed(_))
            )
        {
            return;
        }
        if !self.loading_agents.insert(agent_id.to_owned()) {
            return;
        }
        #[cfg(not(test))]
        {
            let id = agent_id.to_owned();
            let tx = self.tx.clone();
            let wake = self.wake.clone();
            std::thread::Builder::new()
                .name("koru-code-agent-models".into())
                .spawn(move || {
                    let state = match (connect_ai_gateway_client(), AiProviderId::parse(&id)) {
                        (Ok(c), Ok(pid)) => {
                            let mut asks = 0;
                            let answer = loop {
                                asks += 1;
                                let resp = if force_refresh && asks == 1 {
                                    c.ai().refresh_agent_models(&pid)
                                } else {
                                    c.ai().discover_agent_models(&pid)
                                };
                                match resp {
                                    Err(failure)
                                        if failure.code == AGENT_MODELS_LISTING
                                            && asks < LISTING_ASKS =>
                                    {
                                        std::thread::sleep(std::time::Duration::from_millis(250));
                                    }
                                    other => break other,
                                }
                            };
                            match answer {
                                Ok(resp) => AgentModelsState::Listed(resp.models),
                                Err(failure) if failure.code == AGENT_MODELS_LISTING => {
                                    AgentModelsState::Pending
                                }
                                Err(failure) => {
                                    tracing::warn!(
                                        target: "koru_code::agent_picker",
                                        agent = %id,
                                        code = failure.code.as_str(),
                                        "Code agent model discovery failed"
                                    );
                                    AgentModelsState::Failed
                                }
                            }
                        }
                        (Err(err), _) => {
                            tracing::warn!(
                                target: "koru_code::agent_picker",
                                agent = %id,
                                error = %err,
                                "Code agent model discovery could not open gateway client"
                            );
                            AgentModelsState::Failed
                        }
                        (_, Err(_)) => AgentModelsState::Failed,
                    };
                    let _ = tx.send(ModelsReply {
                        agent_id: id,
                        state,
                    });
                    if let Some(proxy) = wake {
                        let _ = proxy.send_event(Wake::Session);
                    }
                })
                .ok();
        }
        #[cfg(test)]
        {
            let _ = (&self.tx, &self.wake, force_refresh);
        }
    }

    fn query_text(&self) -> String {
        self.query_input
            .as_ref()
            .map(|i| i.raw_text().trim().to_owned())
            .unwrap_or_default()
    }

    fn rebuild_items(&mut self, agents: &[AgentOption]) {
        self.items.clear();
        let query = self.query_text();
        let q_lower = query.to_ascii_lowercase();

        if !q_lower.is_empty() {
            // Search spans every available agent (matching koru-ai-ui D67).
            for (idx, agent) in agents.iter().enumerate() {
                let mut matches = Vec::new();
                if "default".contains(&q_lower) || agent.label.to_ascii_lowercase().contains(&q_lower)
                {
                    matches.push((AGENT_DEFAULT_MODEL.to_owned(), "Default".to_owned()));
                }
                if let Some(AgentModelsState::Listed(models)) = self.models_by_agent.get(&agent.id)
                {
                    for m in models
                        .iter()
                        .filter(|m| !m.legacy && m.id != AGENT_DEFAULT_MODEL)
                    {
                        let lbl = model_display_name(m);
                        if lbl.to_ascii_lowercase().contains(&q_lower)
                            || m.id.to_ascii_lowercase().contains(&q_lower)
                        {
                            matches.push((m.id.clone(), lbl));
                        }
                    }
                }
                if !matches.is_empty() {
                    self.items.push(ListItem::Heading {
                        agent_id: agent.id.clone(),
                        label: agent.label.clone(),
                    });
                    for (mid, mlbl) in matches {
                        self.items.push(ListItem::Model {
                            agent_index: idx,
                            agent_id: agent.id.clone(),
                            model_id: mid,
                            label: mlbl,
                        });
                    }
                }
            }
            if self.items.is_empty() {
                self.items.push(ListItem::Note("No matching models".to_owned()));
            }
            return;
        }

        let Some(agent) = agents.get(self.rail_index) else {
            return;
        };
        let default_label = match self.models_by_agent.get(&agent.id) {
            Some(AgentModelsState::Listed(models)) => models
                .iter()
                .find(|m| m.id == AGENT_DEFAULT_MODEL)
                .and_then(|m| m.name.as_deref())
                .filter(|n| !n.trim().is_empty())
                .map(|n| n.trim().to_owned())
                .unwrap_or_else(|| "Default".to_owned()),
            _ => "Default".to_owned(),
        };
        self.items.push(ListItem::Model {
            agent_index: self.rail_index,
            agent_id: agent.id.clone(),
            model_id: AGENT_DEFAULT_MODEL.to_owned(),
            label: default_label,
        });

        let loading = self.loading_agents.contains(&agent.id);
        match self.models_by_agent.get(&agent.id) {
            Some(AgentModelsState::Listed(models)) => {
                for m in models
                    .iter()
                    .filter(|m| !m.legacy && m.id != AGENT_DEFAULT_MODEL)
                {
                    self.items.push(ListItem::Model {
                        agent_index: self.rail_index,
                        agent_id: agent.id.clone(),
                        model_id: m.id.clone(),
                        label: model_display_name(m),
                    });
                }
            }
            _ if loading => {
                self.items.push(ListItem::Note("Loading models…".to_owned()));
            }
            Some(AgentModelsState::Pending) => {
                self.items.push(ListItem::Note("Loading models…".to_owned()));
            }
            Some(AgentModelsState::Failed) => {
                self.items.push(ListItem::Note(
                    "Couldn't load models — click ↻ to retry".to_owned(),
                ));
            }
            None => {}
        }
    }

    fn clamp_scroll(&mut self) {
        let content_h = self.items.len() as f32 * ROW_H;
        let max_scroll = (content_h - self.list_rect.h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, max_scroll);
    }

    fn resolve_footer_target(
        &self,
        agents: &[AgentOption],
        selected_agent: usize,
        selected_model: &str,
    ) -> Option<FooterTarget> {
        let agent = agents.get(selected_agent)?;
        let AgentModelsState::Listed(models) = self.models_by_agent.get(&agent.id)? else {
            return None;
        };
        let wanted = if selected_model.is_empty() {
            AGENT_DEFAULT_MODEL
        } else {
            selected_model
        };
        let (view, context_on) = models
            .iter()
            .find(|m| m.id == wanted)
            .map(|m| (m, false))
            .or_else(|| {
                models
                    .iter()
                    .find(|m| m.context.as_ref().is_some_and(|c| c.id == wanted))
                    .map(|m| (m, true))
            })?;
        let reasoning_control = view
            .reasoning
            .clone()
            .filter(|c| !effort_stops(c).is_empty());
        let fast_default = view.fast.map(|f| f.on_by_default);
        let context_id = view.context.as_ref().map(|c| c.id.clone());
        let context_tokens = view.context.as_ref().map(|c| c.tokens);
        if reasoning_control.is_none() && fast_default.is_none() && context_id.is_none() {
            return None;
        }
        Some(FooterTarget {
            agent_index: selected_agent,
            agent_id: agent.id.clone(),
            model_id: wanted.to_owned(),
            model_label: model_display_name(view),
            base_model_id: view.id.clone(),
            reasoning_control,
            reasoning_choice: agent.reasoning,
            fast_default,
            fast_choice: agent.fast,
            context_id,
            context_tokens,
            context_on,
        })
    }

    fn model_has_footer_controls(&self, agent_id: &str, model_id: &str) -> bool {
        let Some(AgentModelsState::Listed(models)) = self.models_by_agent.get(agent_id) else {
            return false;
        };
        let wanted = if model_id.is_empty() {
            AGENT_DEFAULT_MODEL
        } else {
            model_id
        };
        models
            .iter()
            .find(|m| {
                m.id == wanted || m.context.as_ref().is_some_and(|c| c.id == wanted)
            })
            .is_some_and(|m| {
                m.reasoning
                    .as_ref()
                    .is_some_and(|c| !effort_stops(c).is_empty())
                    || m.fast.is_some()
                    || m.context.is_some()
            })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        scene_out: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        anchor: Rect,
        viewport: (f32, f32),
        agents: &[AgentOption],
        selected_agent: usize,
        selected_model: &str,
        caret_on: bool,
    ) {
        if !self.open {
            return;
        }
        self.poll();
        self.rebuild_items(agents);

        self.footer_target = self.resolve_footer_target(agents, selected_agent, selected_model);
        self.effort_rects.clear();
        self.fast_rect = None;
        self.context_rect = None;

        let footer_h = if let Some(ft) = &self.footer_target {
            let has_levels = ft.reasoning_control.is_some();
            let has_second_row =
                has_levels || ft.fast_default.is_some() || ft.context_id.is_some();
            let mut h = 1.0 + FOOTER_TOP_PAD + FOOTER_BOTTOM_PAD;
            if has_levels {
                h += STRIP_H;
                if has_second_row {
                    h += FOOTER_ROW_GAP + PILL_H;
                }
            } else if has_second_row {
                h += PILL_H;
            }
            h
        } else {
            0.0
        };

        let p = theme::p();
        let panel_w = POPOVER_W.min((viewport.0 - 24.0).max(240.0));
        let list_h = VISIBLE_ROWS as f32 * ROW_H;
        let panel_h = PAD + SEARCH_H + PAD + list_h + PAD + footer_h;

        // Open upward above the trigger when near the bottom, else below.
        let space_below = viewport.1 - (anchor.y + anchor.h) - 12.0;
        let space_above = anchor.y - 12.0;
        let y = if space_below >= panel_h || space_below >= space_above {
            (anchor.y + anchor.h + 6.0).min((viewport.1 - panel_h - 12.0).max(12.0))
        } else {
            (anchor.y - panel_h - 6.0).max(12.0)
        };
        let x = anchor.x.clamp(12.0, (viewport.0 - panel_w - 12.0).max(12.0));
        let panel = Rect::new(x, y, panel_w, panel_h);
        self.panel_rect = panel;

        let _panel_scope = scene::floating_panel_scope(
            scene_out,
            root,
            panel.x,
            panel.y,
            panel.w,
            panel.h,
            &scene::Panel::popover(8.0),
        );

        // ---------------- Left agent rail ----------------
        let rail_rect = Rect::new(panel.x, panel.y, RAIL_W, panel.h);
        let rail_clip = RoundedRect::new(
            panel.x as f64,
            panel.y as f64,
            (panel.x + RAIL_W) as f64,
            (panel.y + panel.h) as f64,
            0.0,
        );
        scene_out.push_clip_layer(vello::peniko::Fill::NonZero, root, &rail_clip);
        scene::fill(
            scene_out,
            root,
            p.ground,
            &scene::rrect(panel.x, panel.y, panel.w, panel.h, 8.0),
        );
        scene_out.pop_layer();
        scene::fill(
            scene_out,
            root,
            p.panel_border,
            &scene::rect(panel.x + RAIL_W, panel.y, 1.0, panel.h),
        );

        self.rail_rects.clear();
        let searching = !self.query_text().is_empty();
        for (i, agent) in agents.iter().enumerate() {
            let bx = rail_rect.x + (RAIL_W - RAIL_BTN) * 0.5;
            let by = rail_rect.y + PAD + i as f32 * (RAIL_BTN + RAIL_GAP);
            if by + RAIL_BTN > rail_rect.y + rail_rect.h - 4.0 {
                break;
            }
            let r = Rect::new(bx, by, RAIL_BTN, RAIL_BTN);
            self.rail_rects.push(r);
            let active = !searching && i == self.rail_index;
            let hovered = self.hover == Some(PopoverHover::Rail(i));
            let rr = scene::rrect(r.x, r.y, r.w, r.h, 6.0);
            if active {
                scene::fill(scene_out, root, p.row_chosen, &rr);
            } else if hovered {
                scene::fill(scene_out, root, p.hover_tint, &rr);
            }
            let fg = if agent.ready {
                p.text
            } else {
                p.text_dim.multiply_alpha(0.55)
            };
            let icon_box = Rect::new(r.x + 7.0, r.y + 7.0, 18.0, 18.0);
            draw_agent_mark(scene_out, root, engine, &agent.id, icon_box, fg);
        }

        // ---------------- Right content column ----------------
        let col_x = panel.x + RAIL_W + 1.0 + PAD;
        let col_w = (panel.w - RAIL_W - 1.0 - PAD * 2.0).max(40.0);

        // Search row + refresh button
        let ref_s = 28.0_f32;
        let refresh_rect = Rect::new(
            col_x + col_w - ref_s,
            panel.y + PAD + (SEARCH_H - ref_s) * 0.5,
            ref_s,
            ref_s,
        );
        self.refresh_rect = refresh_rect;
        if self.hover == Some(PopoverHover::Refresh) {
            scene::fill(
                scene_out,
                root,
                p.hover_tint,
                &scene::rrect(
                    refresh_rect.x,
                    refresh_rect.y,
                    refresh_rect.w,
                    refresh_rect.h,
                    6.0,
                ),
            );
        }
        let ref_ico = engine.icon_layout(icons::ARROWS_CLOCKWISE, 14.0);
        let rix = refresh_rect.x + (refresh_rect.w - ref_ico.width()) * 0.5;
        let riy = scene::centre_y_in(&ref_ico, refresh_rect);
        scene::draw_layout(scene_out, root, &ref_ico, rix, riy, Some(p.text_dim));

        let search_rect = Rect::new(col_x, panel.y + PAD, (refresh_rect.x - 6.0 - col_x).max(40.0), SEARCH_H);
        self.search_rect = search_rect;
        scene::fill(
            scene_out,
            root,
            p.ground,
            &scene::rrect(search_rect.x, search_rect.y, search_rect.w, search_rect.h, 6.0),
        );
        let input_rect = Rect::new(
            search_rect.x + 10.0,
            search_rect.y + 4.0,
            (search_rect.w - 20.0).max(20.0),
            search_rect.h - 8.0,
        );
        self.search_input_rect = input_rect;
        let input = self
            .query_input
            .get_or_insert_with(|| TextInput::new(engine, theme::role::ui()));
        input.draw(
            scene_out,
            root,
            engine,
            input_rect,
            InputStyle::bare(theme::role::ui()).caret_shown(caret_on),
            Some("Search models…"),
            true,
        );

        // Scrollable model list
        let list_y = search_rect.y + search_rect.h + PAD;
        let list_rect = Rect::new(col_x, list_y, col_w, list_h);
        self.list_rect = list_rect;
        self.clamp_scroll();

        let _list_scope = inspect::scope(
            "AgentModelList",
            "list",
            root,
            scene::rect(list_rect.x, list_rect.y, list_rect.w, list_rect.h),
            |r| {
                r.property("items", self.items.len(), "model rows");
            },
        );

        let clip = RoundedRect::new(
            list_rect.x as f64,
            list_rect.y as f64,
            (list_rect.x + list_rect.w) as f64,
            (list_rect.y + list_rect.h) as f64,
            0.0,
        );
        scene_out.push_clip_layer(vello::peniko::Fill::NonZero, root, &clip);

        let first = (self.scroll / ROW_H).floor().max(0.0) as usize;
        let count = (list_rect.h / ROW_H).ceil() as usize + 2;
        let end = (first + count).min(self.items.len());
        let needs_scrollbar = self.items.len() as f32 * ROW_H > list_rect.h + 1.0;
        let row_w = if needs_scrollbar {
            (list_rect.w - 8.0).max(20.0)
        } else {
            list_rect.w
        };

        for idx in first..end {
            let ry = list_rect.y + idx as f32 * ROW_H - self.scroll;
            let row_rect = Rect::new(list_rect.x, ry, row_w, ROW_H);
            match &self.items[idx] {
                ListItem::Heading { agent_id, label } => {
                    let ico_box = Rect::new(row_rect.x + 8.0, row_rect.y + 8.0, 14.0, 14.0);
                    draw_agent_mark(scene_out, root, engine, agent_id, ico_box, p.text_dim);
                    let lbl = engine.simple_layout(label, theme::role::meta());
                    let ly = scene::centre_y_in(&lbl, row_rect);
                    scene::draw_layout(
                        scene_out,
                        root,
                        &lbl,
                        row_rect.x + 28.0,
                        ly,
                        Some(p.text_dim),
                    );
                }
                ListItem::Note(msg) => {
                    let lbl = engine.simple_layout(msg, theme::role::meta());
                    let ly = scene::centre_y_in(&lbl, row_rect);
                    scene::draw_layout(
                        scene_out,
                        root,
                        &lbl,
                        row_rect.x + 10.0,
                        ly,
                        Some(p.text_dim),
                    );
                }
                ListItem::Model {
                    agent_index,
                    model_id,
                    label,
                    ..
                } => {
                    let is_selected = *agent_index == selected_agent
                        && (model_id == selected_model
                            || (selected_model.is_empty() && model_id == AGENT_DEFAULT_MODEL)
                            || self.footer_target.as_ref().is_some_and(|ft| {
                                ft.agent_index == *agent_index
                                    && ft.base_model_id == *model_id
                                    && ft.context_on
                            }));
                    let is_hot =
                        self.hover == Some(PopoverHover::Row(idx)) || self.highlight == Some(idx);
                    let rr = scene::rrect(row_rect.x, row_rect.y, row_rect.w, row_rect.h, 6.0);
                    if is_selected {
                        scene::fill(scene_out, root, p.row_chosen, &rr);
                    } else if is_hot {
                        scene::fill(scene_out, root, p.hover_tint, &rr);
                    }

                    let check_reserve = if is_selected { 24.0 } else { 8.0 };
                    let max_w = (row_rect.w - 10.0 - check_reserve).max(20.0);
                    let elided = engine.elided(label, theme::role::ui(), max_w);
                    let lbl = engine.simple_layout(&elided, theme::role::ui());
                    let ly = scene::centre_y_in(&lbl, row_rect);
                    scene::draw_layout(
                        scene_out,
                        root,
                        &lbl,
                        row_rect.x + 10.0,
                        ly,
                        Some(p.text),
                    );

                    if is_selected {
                        let chk = engine.icon_layout(icons::CHECK, 13.0);
                        let cy = scene::centre_y_in(&chk, row_rect);
                        scene::draw_layout(
                            scene_out,
                            root,
                            &chk,
                            row_rect.x + row_rect.w - 10.0 - chk.width(),
                            cy,
                            Some(p.text_dim),
                        );
                    }
                }
            }
        }

        scene_out.pop_layer();

        // Overlay scrollbar thumb when the list scrolls
        if needs_scrollbar {
            let total_h = self.items.len() as f32 * ROW_H;
            let thumb_h = ((list_rect.h / total_h) * list_rect.h).clamp(24.0, list_rect.h);
            let max_scroll = (total_h - list_rect.h).max(1.0);
            let ratio = (self.scroll / max_scroll).clamp(0.0, 1.0);
            let thumb_y = list_rect.y + ratio * (list_rect.h - thumb_h);
            scene::fill(
                scene_out,
                root,
                p.scrollbar_thumb,
                &scene::rrect(list_rect.x + list_rect.w - 4.0, thumb_y, 4.0, thumb_h, 2.0),
            );
        }

        // ---------------- Effort / Fast / Context footer (standard koru-ai-ui contract) ----------------
        if let Some(ft) = self.footer_target.clone() {
            let lang = crate::format::lang();
            let footer_y = list_rect.y + list_rect.h + PAD;
            // Hairline divider across the right column.
            scene::fill(
                scene_out,
                root,
                p.panel_border,
                &scene::rect(panel.x + RAIL_W + 1.0, footer_y, panel.w - RAIL_W - 1.0, 1.0),
            );
            let mut fy = footer_y + 1.0 + FOOTER_TOP_PAD;

            // 1. Effort strip (segmented control)
            if let Some(control) = &ft.reasoning_control {
                let stops = effort_stops(control);
                if !stops.is_empty() {
                    let resolved = resolve_effort(control, ft.reasoning_choice);
                    let strip = Rect::new(col_x, fy, col_w, STRIP_H);
                    let strip_rr = scene::rrect(strip.x, strip.y, strip.w, strip.h, 6.0);
                    scene::fill(scene_out, root, p.chip_bg, &strip_rr);

                    let inset = 2.0_f32;
                    let n = stops.len() as f32;
                    let seg_w = ((strip.w - inset * 2.0 - inset * (n - 1.0)) / n).max(12.0);
                    let seg_h = (strip.h - inset * 2.0).max(12.0);
                    for (i, stop) in stops.iter().copied().enumerate() {
                        let sx = strip.x + inset + i as f32 * (seg_w + inset);
                        let sy = strip.y + inset;
                        let seg_rect = Rect::new(sx, sy, seg_w, seg_h);
                        self.effort_rects.push((stop, seg_rect));
                        let selected = resolved == Some(stop);
                        let hovered = self.hover == Some(PopoverHover::Effort(i));
                        let seg_rr = scene::rrect(seg_rect.x, seg_rect.y, seg_rect.w, seg_rect.h, 4.5);
                        if selected {
                            scene::fill(scene_out, root, p.bg, &seg_rr);
                            scene::stroke(scene_out, root, p.control_border, 1.0, &seg_rr);
                        } else if hovered {
                            scene::fill(scene_out, root, p.hover_tint, &seg_rr);
                        }
                        let word = effort_short_word(lang, stop);
                        let lbl = engine.simple_layout(&word, theme::role::meta());
                        let lx = seg_rect.x + (seg_rect.w - lbl.width()) * 0.5;
                        let ly = scene::centre_y_in(&lbl, seg_rect);
                        let fg = if selected { p.text } else { p.text_dim };
                        scene::draw_layout(scene_out, root, &lbl, lx, ly, Some(fg));
                    }
                    fy += STRIP_H + FOOTER_ROW_GAP;
                }
            }

            // 2. Second row: ⚡ Fast pill, 1M context pill, and right-aligned effort readout
            let mut px = col_x;
            let row_rect = Rect::new(col_x, fy, col_w, PILL_H);

            if let Some(default_on) = ft.fast_default {
                let on = ft.fast_choice.unwrap_or(default_on);
                let fast_label = t(lang, I18nKey::AiModelFast);
                let bolt = engine.icon_layout(LIGHTNING, 12.0);
                let lbl = engine.simple_layout(fast_label, theme::role::meta());
                let pw = 9.0 + bolt.width() + 4.0 + lbl.width() + 9.0;
                let pill = Rect::new(px, fy, pw, PILL_H);
                self.fast_rect = Some(pill);
                let hovered = self.hover == Some(PopoverHover::Fast);
                let rr = scene::rrect(pill.x, pill.y, pill.w, pill.h, PILL_H * 0.5);
                if on {
                    scene::fill(scene_out, root, p.accent.multiply_alpha(0.14), &rr);
                    scene::stroke(scene_out, root, p.accent.multiply_alpha(0.55), 1.0, &rr);
                } else {
                    scene::fill(
                        scene_out,
                        root,
                        if hovered { p.hover_tint } else { p.bg },
                        &rr,
                    );
                    scene::stroke(scene_out, root, p.control_border, 1.0, &rr);
                }
                let fg = if on { p.accent } else { p.text_dim };
                let by = scene::centre_y_in(&bolt, pill);
                let ly = scene::centre_y_in(&lbl, pill);
                scene::draw_layout(scene_out, root, &bolt, pill.x + 9.0, by, Some(fg));
                scene::draw_layout(
                    scene_out,
                    root,
                    &lbl,
                    pill.x + 9.0 + bolt.width() + 4.0,
                    ly,
                    Some(fg),
                );
                px += pw + PILL_GAP;
            }

            if let Some(tokens) = ft.context_tokens {
                let on = ft.context_on;
                let ctx_label = context_pill_label(tokens);
                let lbl = engine.simple_layout(&ctx_label, theme::role::meta());
                let pw = 10.0 + lbl.width() + 10.0;
                let pill = Rect::new(px, fy, pw, PILL_H);
                self.context_rect = Some(pill);
                let hovered = self.hover == Some(PopoverHover::Context);
                let rr = scene::rrect(pill.x, pill.y, pill.w, pill.h, PILL_H * 0.5);
                if on {
                    scene::fill(scene_out, root, p.accent.multiply_alpha(0.14), &rr);
                    scene::stroke(scene_out, root, p.accent.multiply_alpha(0.55), 1.0, &rr);
                } else {
                    scene::fill(
                        scene_out,
                        root,
                        if hovered { p.hover_tint } else { p.bg },
                        &rr,
                    );
                    scene::stroke(scene_out, root, p.control_border, 1.0, &rr);
                }
                let fg = if on { p.accent } else { p.text_dim };
                let ly = scene::centre_y_in(&lbl, pill);
                scene::draw_layout(scene_out, root, &lbl, pill.x + 10.0, ly, Some(fg));
                px += pw + PILL_GAP;
            }

            if let Some(control) = &ft.reasoning_control {
                let text = effort_readout(lang, control, ft.reasoning_choice);
                let avail = (col_x + col_w - px).max(0.0);
                if avail > 24.0 {
                    let elided = engine.elided(&text, theme::role::meta(), avail);
                    let lbl = engine.simple_layout(&elided, theme::role::meta());
                    let rx = (col_x + col_w - lbl.width()).max(px);
                    let ry = scene::centre_y_in(&lbl, row_rect);
                    scene::draw_layout(scene_out, root, &lbl, rx, ry, Some(p.text_dim));
                }
            }
        }
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        self.pointer = (x, y);
        if !self.open {
            return false;
        }
        let next = if !self.panel_rect.contains(x, y) {
            None
        } else if let Some(idx) = self.rail_rects.iter().position(|r| r.contains(x, y)) {
            Some(PopoverHover::Rail(idx))
        } else if self.refresh_rect.contains(x, y) {
            Some(PopoverHover::Refresh)
        } else if self.search_rect.contains(x, y) {
            Some(PopoverHover::Search)
        } else if let Some(idx) = self.effort_rects.iter().position(|(_, r)| r.contains(x, y)) {
            Some(PopoverHover::Effort(idx))
        } else if self.fast_rect.is_some_and(|r| r.contains(x, y)) {
            Some(PopoverHover::Fast)
        } else if self.context_rect.is_some_and(|r| r.contains(x, y)) {
            Some(PopoverHover::Context)
        } else if let Some(idx) = self.row_at(x, y) {
            Some(PopoverHover::Row(idx))
        } else {
            None
        };
        if next != self.hover {
            self.hover = next;
            true
        } else {
            false
        }
    }

    /// Handle a click while the popover is open.
    /// Returns `(consumed, Option<AgentModelChoice>)`.
    /// Clicking outside the popover closes it and returns `(true, None)`.
    pub fn pointer_press(
        &mut self,
        engine: &mut TextEngine,
        agents: &[AgentOption],
        x: f32,
        y: f32,
    ) -> (bool, Option<AgentModelChoice>) {
        if !self.open {
            return (false, None);
        }
        if !self.panel_rect.contains(x, y) {
            self.close();
            return (true, None);
        }

        if let Some(idx) = self.rail_rects.iter().position(|r| r.contains(x, y)) {
            if idx < agents.len() {
                self.rail_index = idx;
                self.scroll = 0.0;
                self.highlight = None;
                if let Some(input) = self.query_input.as_mut() {
                    input.set_text(engine, "");
                }
                let id = agents[idx].id.clone();
                self.request_models(&id, false);
            }
            return (true, None);
        }

        if self.refresh_rect.contains(x, y) {
            if let Some(agent) = agents.get(self.rail_index) {
                let id = agent.id.clone();
                self.request_models(&id, true);
            }
            return (true, None);
        }

        if self.search_rect.contains(x, y) {
            let input_rect = self.search_input_rect;
            let input = self
                .query_input
                .get_or_insert_with(|| TextInput::new(engine, theme::role::ui()));
            input.click(engine, input_rect, x, y);
            return (true, None);
        }

        if let Some((stop, _)) = self.effort_rects.iter().find(|(_, r)| r.contains(x, y)).copied()
            && let Some(ft) = self.footer_target.clone()
            && let Some(control) = &ft.reasoning_control
        {
            let next = if default_effort_level(control) == Some(stop) {
                ReasoningChoice::Default
            } else {
                stop
            };
            return (
                true,
                Some(AgentModelChoice {
                    agent_index: ft.agent_index,
                    agent_id: ft.agent_id,
                    model_id: ft.model_id,
                    model_label: ft.model_label,
                    reasoning: next,
                    fast: ft.fast_choice,
                }),
            );
        }

        if self.fast_rect.is_some_and(|r| r.contains(x, y))
            && let Some(ft) = self.footer_target.clone()
            && let Some(default_on) = ft.fast_default
        {
            let current_on = ft.fast_choice.unwrap_or(default_on);
            return (
                true,
                Some(AgentModelChoice {
                    agent_index: ft.agent_index,
                    agent_id: ft.agent_id,
                    model_id: ft.model_id,
                    model_label: ft.model_label,
                    reasoning: ft.reasoning_choice,
                    fast: Some(!current_on),
                }),
            );
        }

        if self.context_rect.is_some_and(|r| r.contains(x, y))
            && let Some(ft) = self.footer_target.clone()
            && let Some(ctx_id) = ft.context_id
        {
            let next_model = if ft.context_on {
                ft.base_model_id
            } else {
                ctx_id
            };
            return (
                true,
                Some(AgentModelChoice {
                    agent_index: ft.agent_index,
                    agent_id: ft.agent_id,
                    model_id: next_model,
                    model_label: ft.model_label,
                    reasoning: ft.reasoning_choice,
                    fast: ft.fast_choice,
                }),
            );
        }

        if let Some(idx) = self.row_at(x, y) {
            if let Some(ListItem::Model {
                agent_index,
                agent_id,
                model_id,
                label,
            }) = self.items.get(idx).cloned()
            {
                // Keep the popover open when the chosen model exposes Effort, Fast,
                // or Context controls so the person can set them without reopening
                // (matching koru-ai-ui's model picker).
                if !self.model_has_footer_controls(&agent_id, &model_id) {
                    self.close();
                }
                return (
                    true,
                    Some(AgentModelChoice {
                        agent_index,
                        agent_id,
                        model_id,
                        model_label: label,
                        reasoning: ReasoningChoice::Default,
                        fast: None,
                    }),
                );
            }
        }
        (true, None)
    }

    pub fn key(
        &mut self,
        engine: &mut TextEngine,
        agents: &[AgentOption],
        key: &Key,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> (bool, Option<AgentModelChoice>) {
        if !self.open {
            return (false, None);
        }
        match key {
            Key::Named(NamedKey::Escape) => {
                self.close();
                return (true, None);
            }
            Key::Named(NamedKey::ArrowDown) => {
                self.step_highlight(1);
                return (true, None);
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.step_highlight(-1);
                return (true, None);
            }
            Key::Named(NamedKey::Enter) => {
                let target = self.highlight.or_else(|| {
                    self.items
                        .iter()
                        .position(|i| matches!(i, ListItem::Model { .. }))
                });
                if let Some(idx) = target
                    && let Some(ListItem::Model {
                        agent_index,
                        agent_id,
                        model_id,
                        label,
                    }) = self.items.get(idx).cloned()
                {
                    self.close();
                    return (
                        true,
                        Some(AgentModelChoice {
                            agent_index,
                            agent_id,
                            model_id,
                            model_label: label,
                            reasoning: ReasoningChoice::Default,
                            fast: None,
                        }),
                    );
                }
                return (true, None);
            }
            _ => {}
        }
        let input = self
            .query_input
            .get_or_insert_with(|| TextInput::new(engine, theme::role::ui()));
        input.key(engine, key, text, mods);
        self.scroll = 0.0;
        self.highlight = None;
        self.rebuild_items(agents);
        (true, None)
    }

    pub fn scroll_by(&mut self, delta: MouseScrollDelta) -> bool {
        if !self.open || !self.panel_rect.contains(self.pointer.0, self.pointer.1) {
            return false;
        }
        let dy = match delta {
            MouseScrollDelta::LineDelta(_, y) => -y * ROW_H * 2.0,
            MouseScrollDelta::PixelDelta(p) => -(p.y as f32),
        };
        self.scroll += dy;
        self.clamp_scroll();
        true
    }

    pub fn cursor_icon(&self) -> Option<CursorIcon> {
        if !self.open {
            return None;
        }
        if !self.panel_rect.contains(self.pointer.0, self.pointer.1) {
            return Some(CursorIcon::Default);
        }
        Some(match self.hover {
            Some(PopoverHover::Search) => CursorIcon::Text,
            Some(
                PopoverHover::Rail(_)
                | PopoverHover::Refresh
                | PopoverHover::Row(_)
                | PopoverHover::Effort(_)
                | PopoverHover::Fast
                | PopoverHover::Context,
            ) => koru_ui::cursor::PRESS,
            None => CursorIcon::Default,
        })
    }

    fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        if !self.list_rect.contains(x, y) {
            return None;
        }
        let rel_y = y - self.list_rect.y + self.scroll;
        if rel_y < 0.0 {
            return None;
        }
        let idx = (rel_y / ROW_H).floor() as usize;
        matches!(self.items.get(idx), Some(ListItem::Model { .. })).then_some(idx)
    }

    fn step_highlight(&mut self, dir: isize) {
        let selectable: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| matches!(item, ListItem::Model { .. }).then_some(i))
            .collect();
        if selectable.is_empty() {
            return;
        }
        let next = match self.highlight {
            Some(cur) => {
                let pos = selectable.iter().position(|&i| i == cur).unwrap_or(0);
                if dir > 0 {
                    selectable[(pos + 1) % selectable.len()]
                } else {
                    selectable[(pos + selectable.len() - 1) % selectable.len()]
                }
            }
            None => {
                if dir > 0 {
                    selectable[0]
                } else {
                    *selectable.last().unwrap()
                }
            }
        };
        self.highlight = Some(next);
        let top = next as f32 * ROW_H;
        let bottom = top + ROW_H;
        if top < self.scroll {
            self.scroll = top;
        } else if bottom > self.scroll + self.list_rect.h {
            self.scroll = (bottom - self.list_rect.h).max(0.0);
        }
    }

    #[cfg(test)]
    pub fn set_models_for_test(&mut self, agent_id: &str, models: Vec<AgentModelView>) {
        self.models_by_agent
            .insert(agent_id.to_owned(), AgentModelsState::Listed(models));
    }
}

/// Draw an agent's vector brand mark (or fallback icon) inside `rect`.
pub fn draw_agent_mark(
    scene_out: &mut Scene,
    root: Affine,
    engine: &mut TextEngine,
    agent_id: &str,
    rect: Rect,
    color: vello::peniko::Color,
) {
    match koru_ai_ui::provider_mark(agent_id) {
        Some(brand::ProfileMark::Brand(icon)) => {
            scene::draw_brand_icon(scene_out, root, rect, color, icon);
        }
        Some(brand::ProfileMark::Glyph(glyph)) => {
            let layout = engine.icon_layout(glyph, rect.h);
            scene::draw_layout(
                scene_out,
                root,
                &layout,
                rect.x + (rect.w - layout.width()) * 0.5,
                rect.y + (rect.h - layout.height()) * 0.5,
                Some(color),
            );
        }
        None => {
            let layout = engine.icon_layout(icons::SPARKLE, rect.h);
            scene::draw_layout(
                scene_out,
                root,
                &layout,
                rect.x + (rect.w - layout.width()) * 0.5,
                rect.y + (rect.h - layout.height()) * 0.5,
                Some(color),
            );
        }
    }
}

/// Human-friendly display name for a coding agent key (e.g. `"opencode"` → `"OpenCode"`).
pub fn friendly_agent_name(key: &str) -> String {
    let trimmed = key.strip_prefix("agent-").unwrap_or(key);
    match trimmed.to_ascii_lowercase().as_str() {
        "claude" => "Claude".to_owned(),
        "codex" => "Codex".to_owned(),
        "opencode" => "OpenCode".to_owned(),
        "gemini" => "Gemini".to_owned(),
        "copilot" => "GitHub Copilot".to_owned(),
        "cursor" => "Cursor".to_owned(),
        "pi" => "Pi".to_owned(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
                None => "Agent".to_owned(),
            }
        }
    }
}

fn model_display_name(model: &AgentModelView) -> String {
    if let Some(name) = model.name.as_deref()
        && !name.trim().is_empty()
    {
        return name.trim().to_owned();
    }
    model.id.clone()
}

pub(crate) fn effort_stops(control: &ReasoningControl) -> Vec<ReasoningChoice> {
    match control {
        ReasoningControl::Unsupported => Vec::new(),
        ReasoningControl::Toggle { .. } => vec![ReasoningChoice::Off, ReasoningChoice::On],
        ReasoningControl::Levels {
            values,
            supports_off,
            ..
        } => {
            let mut stops = Vec::with_capacity(values.len() + 1);
            if *supports_off {
                stops.push(ReasoningChoice::Off);
            }
            stops.extend(values.iter().map(|level| ReasoningChoice::Level(*level)));
            stops
        }
    }
}

pub(crate) fn resolve_effort(
    control: &ReasoningControl,
    choice: ReasoningChoice,
) -> Option<ReasoningChoice> {
    match control {
        ReasoningControl::Unsupported => None,
        ReasoningControl::Toggle { default_on } => Some(match choice {
            ReasoningChoice::Default => {
                if *default_on {
                    ReasoningChoice::On
                } else {
                    ReasoningChoice::Off
                }
            }
            ReasoningChoice::Off => ReasoningChoice::Off,
            ReasoningChoice::On | ReasoningChoice::Level(_) => ReasoningChoice::On,
        }),
        ReasoningControl::Levels {
            values,
            default,
            supports_off,
        } => Some(match choice {
            ReasoningChoice::Off if *supports_off => ReasoningChoice::Off,
            ReasoningChoice::Level(level) if values.contains(&level) => {
                ReasoningChoice::Level(level)
            }
            _ => default.map_or(ReasoningChoice::Default, ReasoningChoice::Level),
        }),
    }
}

fn default_effort_level(control: &ReasoningControl) -> Option<ReasoningChoice> {
    resolve_effort(control, ReasoningChoice::Default)
        .filter(|level| *level != ReasoningChoice::Default)
}

fn effort_word_key(choice: ReasoningChoice) -> I18nKey {
    match choice {
        ReasoningChoice::Default => I18nKey::AiEffortDefault,
        ReasoningChoice::Off => I18nKey::AiEffortOff,
        ReasoningChoice::On => I18nKey::AiEffortOn,
        ReasoningChoice::Level(ReasoningLevel::Minimal) => I18nKey::AiEffortMinimal,
        ReasoningChoice::Level(ReasoningLevel::Low) => I18nKey::AiEffortLow,
        ReasoningChoice::Level(ReasoningLevel::Medium) => I18nKey::AiEffortMedium,
        ReasoningChoice::Level(ReasoningLevel::High) => I18nKey::AiEffortHigh,
        ReasoningChoice::Level(ReasoningLevel::XHigh) => I18nKey::AiEffortXHigh,
        ReasoningChoice::Level(ReasoningLevel::Max) => I18nKey::AiEffortMax,
    }
}

pub(crate) fn effort_word(lang: Lang, choice: ReasoningChoice) -> String {
    t(lang, effort_word_key(choice)).to_owned()
}

pub(crate) fn effort_short_word(lang: Lang, choice: ReasoningChoice) -> String {
    let key = match choice {
        ReasoningChoice::Level(ReasoningLevel::Minimal) => I18nKey::AiEffortShortMinimal,
        ReasoningChoice::Level(ReasoningLevel::Low) => I18nKey::AiEffortShortLow,
        ReasoningChoice::Level(ReasoningLevel::Medium) => I18nKey::AiEffortShortMedium,
        ReasoningChoice::Level(ReasoningLevel::High) => I18nKey::AiEffortShortHigh,
        ReasoningChoice::Level(ReasoningLevel::XHigh) => I18nKey::AiEffortShortXHigh,
        ReasoningChoice::Level(ReasoningLevel::Max) => I18nKey::AiEffortShortMax,
        other => effort_word_key(other),
    };
    t(lang, key).to_owned()
}

fn effort_readout(lang: Lang, control: &ReasoningControl, choice: ReasoningChoice) -> String {
    let shown = resolve_effort(control, choice).unwrap_or(ReasoningChoice::Default);
    let word = effort_word(lang, shown);
    if choice == ReasoningChoice::Default && default_effort_level(control).is_some() {
        format!("{word} · {}", t(lang, I18nKey::AiEffortDefault))
    } else {
        word
    }
}

fn context_pill_label(tokens: u32) -> String {
    if tokens >= 1_000_000 {
        format!("{}M context", tokens / 1_000_000)
    } else {
        format!("{}K context", tokens / 1_000)
    }
}
