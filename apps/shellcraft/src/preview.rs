use std::borrow::Cow;
use std::sync::Arc;
use std::sync::mpsc::SyncSender;

use craft::egui::{self, Align, Color32, Frame, Key, Layout, RichText, ScrollArea, Stroke, Ui, vec2};
use craft::i18n::Counted;
use craft::theme::{AppSizes, Mode, ModeChoice, SizeTokens, SpaceTokens, Status, StatusColors, StrokeTokens, ThemeDef};
use craft::ui::runtime::{
    env::{Env, Label, RootEnv, Word},
    frame::{self, FrameInput},
};
use craft::ui::style::rgba_color;

const MIN_CONTROL_TARGET: f32 = 24.0;
const COMMAND_PALETTE_SHORTCUT: egui::KeyboardShortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, Key::K);
const SETTINGS_SHORTCUT: egui::KeyboardShortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, Key::Comma);
const SETTINGS_SHORTCUT_LABEL: &str = if cfg!(target_os = "macos") { "⌘ ," } else { "Ctrl+," };

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Screen {
    Terminal,
    Accounts,
    Hosts,
    Agent,
    Palette,
    Settings,
    Tools,
}

impl Screen {
    const NAVIGATION: [Self; 5] = [Self::Terminal, Self::Agent, Self::Accounts, Self::Hosts, Self::Settings];

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "terminal" => Some(Self::Terminal),
            "accounts" => Some(Self::Accounts),
            "hosts" => Some(Self::Hosts),
            "agent" => Some(Self::Agent),
            "palette" => Some(Self::Palette),
            "settings" => Some(Self::Settings),
            "tools" => Some(Self::Tools),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Terminal => "Terminal",
            Self::Accounts => "Accounts",
            Self::Hosts => "Hosts and lanes",
            Self::Agent => "Agent session",
            Self::Palette => "Command palette",
            Self::Settings => "Settings",
            Self::Tools => "Tools",
        }
    }
}

enum PaletteAction {
    Screen(Screen),
    Tab(usize),
    Host(&'static str),
}

pub struct Preview {
    screen: Screen,
    settings: &'static str,
    tab: usize,
    host: &'static str,
    reveal_selected_host: bool,
    focus_screen: bool,
    tools_id: Option<egui::Id>,
    project_popup_opener: Option<egui::Id>,
    header_focus_after_release: Option<HeaderMenuFocus>,
    header_menu_keys_down: [bool; HEADER_MENU_KEYS.len()],
    root: RootEnv,
    theme: Arc<ThemeDef>,
    applied_mode: Option<ModeChoice>,
    status_colors: Option<Status<StatusColors>>,
    palette: bool,
    focus_palette: bool,
    palette_submit_held: bool,
    palette_result_focus: Option<egui::Id>,
    palette_return_focus: Option<egui::Id>,
    filter: String,
    shortcut_filter: String,
    vault_filter: String,
    vault_category: usize,
    vault_category_ids: Option<[egui::Id; VAULT_FILTERS.len()]>,
    notifications: bool,
    notifications_collapsed: bool,
    focus_notifications: bool,
    notifications_opener: Option<egui::Id>,
    sample_notice: bool,
    show_tools_in_capture: bool,
    capture: Option<SyncSender<Arc<egui::ColorImage>>>,
    capture_frames: u8,
    logo: egui::TextureHandle,
}

const PROJECT: &str = "vectorcraft";
const OTHER_PROJECTS: [&str; 2] = ["craft-libs", "shellcraft"];
const TABS: [&str; 4] = ["cargo test (build host)", "vectorcraft-b: git", "Agent session", "craft-libs"];
const HOSTS: [(&str, &str); 5] =
    [("cargo-build", "Online"), ("mac", "This device"), ("mac2", "Online"), ("windows", "Online"), ("windows3", "Offline")];
const SETTINGS: [&str; 8] = ["General", "Appearance", "Keys and shortcuts", "Profiles", "Vault", "Accounts", "Hosts", "Privacy"];
const VAULT_FILTERS: [(&str, &str); 4] = [("All", ""), ("SSH hosts", "SSH host"), ("Keys", "SSH key"), ("API keys", "API key")];
const ACCOUNTS: [(&str, Option<f32>, &str); 6] = [
    ("Claude 1", Some(0.0), "0% left"),
    ("Claude 2", Some(0.62), "62% left"),
    ("Claude 3", Some(0.82), "82% left"),
    ("Codex 1", Some(0.29), "29% left"),
    ("Codex 2", Some(0.91), "91% left"),
    ("Gemini 1", None, "No reading yet"),
];

const BUILD_TRANSCRIPT: &str = concat!(
    "$ git log --oneline -3\n",
    "a41c9e2 SVG import: nested use keeps its transforms\n",
    "7d03b18 Type: baseline shift follows the font size\n",
    "c92e6f0 Layers: drag a sublayer into a closed group\n\n",
    "$ cargo fmt --all -- --check\n\n",
    "$ cargo test -p vectorcraft-engine --test import_fuzz\n",
    "   Compiling vectorcraft-geom v0.14.0\n",
    "   Compiling vectorcraft-text v0.14.0\n",
    "   Compiling vectorcraft-engine v0.14.0\n",
    "    Building [=================>       ] 412/538\n",
    "     Running tests/import_fuzz.rs\n\n",
    "running 24 tests\n",
    "test ai_header_only ... ok\n",
    "test eps_truncated_prolog ... ok\n",
    "test pdf_empty_xref ... ok\n",
    "test svg_deep_group_nesting ... ok\n",
    "test svg_nested_use_depth ... ok",
);

const GIT_TRANSCRIPT: &str = concat!(
    "$ git pull --ff-only\n",
    "Updating c92e6f0..7d03b18\n",
    "Fast-forward\n",
    " crates/text/src/shape.rs | 18 ++++++++++++--\n",
    " 1 file changed, 12 insertions(+), 6 deletions(-)\n\n",
    "$ git status\n",
    "On branch main\n",
    "Your branch is up to date with 'upstream/main'.\n\n",
    "Changes not staged for commit:\n",
    "    modified: crates/engine/src/import/svg.rs\n",
    "    modified: crates/ui-egui/src/panels/layers.rs\n\n",
    "Untracked files:\n",
    "    crates/engine/tests/fixtures/nested-use.svg\n\n",
    "$",
);

fn text(words: &Env, key: &'static str) -> Cow<'static, str> {
    words.view().resolve(&Label::Word(Word::plain(key))).into()
}

fn palette_search_id() -> egui::Id {
    egui::Id::unique("command-palette-search")
}

fn is_traversal_tab(event: &egui::Event) -> bool {
    matches!(event, egui::Event::Key { key: Key::Tab, pressed: true, modifiers, .. } if !modifiers.any() || modifiers.shift_only())
}

fn is_palette_arrow(event: &egui::Event) -> bool {
    matches!(event, egui::Event::Key { key: Key::ArrowUp | Key::ArrowDown, pressed: true, modifiers, .. } if !modifiers.any())
}

fn vault_category_step(event: &egui::Event) -> Option<usize> {
    let egui::Event::Key { key, pressed: true, modifiers, .. } = event else {
        return None;
    };
    match key {
        Key::ArrowRight | Key::ArrowDown if !modifiers.any() => Some(1),
        Key::ArrowLeft | Key::ArrowUp if !modifiers.any() => Some(VAULT_FILTERS.len() - 1),
        _ => None,
    }
}

fn vault_category_arrow(ui: &Ui, selected: usize) -> Option<usize> {
    ui.input(|input| {
        if input.events.iter().any(is_traversal_tab) {
            return None;
        }
        input.events.iter().filter_map(vault_category_step).fold(None, |next, step| Some((next.unwrap_or(selected) + step) % VAULT_FILTERS.len()))
    })
}

fn consume_palette_shortcut(input: &mut egui::InputState) -> bool {
    let mut pressed = false;
    input.events.retain(|event| {
        if let egui::Event::Key { key, modifiers, pressed: true, repeat, .. } = event
            && *key == COMMAND_PALETTE_SHORTCUT.logical_key
            && modifiers.matches_logically(COMMAND_PALETTE_SHORTCUT.modifiers)
        {
            pressed |= !*repeat;
            return false;
        }
        true
    });
    pressed
}

fn consume_settings_shortcut(input: &mut egui::InputState) -> bool {
    let mut pressed = false;
    input.events.retain(|event| {
        if let egui::Event::Key { key, modifiers, pressed: true, repeat, .. } = event
            && *key == SETTINGS_SHORTCUT.logical_key
            && modifiers.matches_exact(SETTINGS_SHORTCUT.modifiers)
        {
            pressed |= !*repeat;
            return false;
        }
        true
    });
    pressed
}

#[cfg(test)]
mod palette_shortcut_tests {
    use super::*;

    #[test]
    fn holding_the_palette_shortcut_does_not_toggle_it_again() {
        let mut input = egui::InputState::default();
        let shortcut = |repeat| egui::Event::Key { key: Key::K, physical_key: None, pressed: true, repeat, modifiers: egui::Modifiers::COMMAND };
        input.events.push(shortcut(false));
        assert!(consume_palette_shortcut(&mut input));
        input.events.extend([shortcut(true), egui::Event::Text("search".to_owned())]);
        assert!(!consume_palette_shortcut(&mut input));
        assert_eq!(input.events, [egui::Event::Text("search".to_owned())]);
    }
}

/// The resolved size tokens the screens lay out with, kept in egui's memory beside the style they belong to.
#[derive(Clone, Copy, Default)]
struct Metrics {
    size: SizeTokens,
    space: SpaceTokens,
    stroke: StrokeTokens,
    /// The font size of the app's name.
    title: f32,
}

impl Metrics {
    fn id() -> egui::Id {
        egui::Id::unique("shellcraft-metrics")
    }

    fn of(ctx: &egui::Context) -> Self {
        ctx.data(|data| data.get_temp(Self::id())).unwrap_or_default()
    }
}

fn action(ui: &mut Ui, words: &Env, label: &'static str, enabled: bool) -> bool {
    action_button(ui, words, text(words, label), enabled).clicked()
}

fn action_button(ui: &mut Ui, words: &Env, label: Cow<'static, str>, enabled: bool) -> egui::Response {
    let response = ui.add_enabled(enabled, egui::Button::new(label));
    if enabled { response } else { response.on_disabled_hover_text(text(words, "Unavailable in this preview")) }
}

// Focus moves between the opener and Close, so one held key must not activate both.
fn notifications_activated(response: &egui::Response) -> bool {
    if !response.clicked() {
        return false;
    }
    if response.clicked_by(egui::PointerButton::Primary) {
        return true;
    }
    response.ctx.input(|input| {
        let mut repeated = false;
        for event in &input.events {
            if let egui::Event::Key { key: Key::Enter | Key::Space, pressed: true, repeat, .. } = event {
                if !*repeat {
                    return true;
                }
                repeated = true;
            }
        }
        !repeated || input.has_accesskit_action_request(response.id, egui::accesskit::Action::Click)
    })
}

fn actions(ui: &mut Ui, words: &Env, labels: &[&'static str]) {
    ui.horizontal_wrapped(|ui| {
        for &label in labels {
            let _ = action(ui, words, label, false);
        }
    });
}

/// Gives the label `response` the heading role in the accessibility tree. Level 1 titles a screen, and level 2 titles a
/// card, a dialog or a group of the sidebar.
fn mark_heading(ui: &Ui, response: &egui::Response, level: usize) {
    ui.ctx().accesskit_node_builder(response.id, |node| {
        // A label keeps its text in the node's value, and a heading keeps it in the node's name.
        if let Some(text) = node.value().map(str::to_owned) {
            node.set_label(text);
            node.clear_value();
        }
        node.set_role(egui::accesskit::Role::Heading);
        // AccessKit counts heading levels from 0.
        node.set_level(level - 1);
    });
}

fn heading(ui: &mut Ui, title: impl Into<RichText>, level: usize) {
    let response = ui.heading(title);
    mark_heading(ui, &response, level);
}

fn reveal_keyboard_focus(response: &egui::Response) {
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
}

fn group_heading(ui: &mut Ui, words: &Env, title: &'static str) {
    let response = ui.label(RichText::new(text(words, title)).strong().weak());
    mark_heading(ui, &response, 2);
}

const HEADER_MENU_KEYS: [Key; 3] = [Key::Enter, Key::Space, Key::Escape];

struct HeaderMenuFocus {
    opener: egui::Id,
    keys_to_release: [bool; HEADER_MENU_KEYS.len()],
}

fn menu_closed_with_escape(opener: &egui::Response, was_shown: bool) -> bool {
    was_shown
        && opener.ctx.input(|input| input.key_pressed(Key::Escape))
        && !egui::Popup::is_id_open(&opener.ctx, egui::Popup::default_response_id(opener))
}

/// Adds a text field with an outline in the control edge color, or the wider focus outline while it has the keyboard.
/// egui draws no outline at rest, and outlines a focused field in the color of selected text.
fn field(ui: &mut Ui, edit: egui::TextEdit<'_>) -> egui::Response {
    let response = ui.add(edit);
    let widgets = &ui.visuals().widgets;
    let look = if response.has_focus() { &widgets.active } else { &widgets.hovered };
    ui.painter().rect_stroke(response.rect, look.corner_radius, look.bg_stroke, egui::StrokeKind::Inside);
    response
}

fn meter(ui: &mut Ui, label: impl Into<egui::WidgetText>, value: f32) {
    let height = 2.0 * Metrics::of(ui.ctx()).size.groove;
    let label = ui.label(label);
    ui.add(egui::ProgressBar::new(value).desired_height(height)).labelled_by(label.id);
}

fn card(ui: &mut Ui, title: impl Into<RichText>, show: impl FnOnce(&mut Ui)) {
    let title = title.into();
    let space = Metrics::of(ui.ctx()).space;
    ui.push_id(title.text().to_owned(), |ui| {
        Frame::group(ui.style()).fill(ui.visuals().window_fill()).inner_margin(space.pad.dialog).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            heading(ui, title, 2);
            ui.add_space(space.gap.stack);
            show(ui);
        });
    });
}

/// Shows `left` and `right` as two equal columns, or `right` under `left` where the columns would be narrower than
/// their content. Stacked, they stay so until the window is widened: a filter that narrows the content of one does not
/// move the other while the user types.
fn split(ui: &mut Ui, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    let ctx = ui.ctx().clone();
    let id = ui.make_persistent_id("split");
    // The least column width the content takes, known once it has overflowed a column.
    let least: f32 = ctx.data(|data| data.get_temp(id)).unwrap_or_default();
    let beside = ui.available_width() >= 2.0 * least + ui.spacing().item_spacing.x;
    ui.columns(if beside { 2 } else { 1 }, |cols| {
        let Some(first) = cols.first_mut() else { return };
        let width = first.available_width();
        left(first);
        if let Some(last) = cols.last_mut() {
            right(last);
        }
        let widest = cols.iter().map(|col| col.min_rect().width()).fold(0.0, f32::max);
        // Half a point allows for rounding.
        if beside && widest > width + 0.5 {
            ctx.data_mut(|data| data.insert_temp(id, widest));
            // egui may decline the discard, and the repaint then shows the new layout.
            ctx.request_discard("the content is wider than its column");
            ctx.request_repaint();
        }
    });
}

impl Preview {
    pub fn new(
        screen: Screen,
        capture: Option<SyncSender<Arc<egui::ColorImage>>>,
        logo: egui::TextureHandle,
        theme: Arc<ThemeDef>,
        sizes: Arc<AppSizes>,
    ) -> Self {
        let mut root = RootEnv::new().mode(ModeChoice::Dark).library_theme(Arc::clone(&theme));
        root.sizes = sizes;
        Self {
            screen: if matches!(screen, Screen::Palette | Screen::Tools) { Screen::Terminal } else { screen },
            settings: "Vault",
            tab: if screen == Screen::Agent { 2 } else { 0 },
            host: "cargo-build",
            reveal_selected_host: false,
            focus_screen: false,
            tools_id: None,
            project_popup_opener: None,
            header_focus_after_release: None,
            header_menu_keys_down: [false; HEADER_MENU_KEYS.len()],
            root,
            theme,
            applied_mode: None,
            status_colors: None,
            palette: screen == Screen::Palette,
            focus_palette: screen == Screen::Palette,
            palette_submit_held: false,
            palette_result_focus: None,
            palette_return_focus: None,
            filter: if screen == Screen::Palette { "run".into() } else { String::new() },
            shortcut_filter: String::new(),
            vault_filter: String::new(),
            vault_category: 0,
            vault_category_ids: None,
            notifications: false,
            notifications_collapsed: false,
            focus_notifications: false,
            notifications_opener: None,
            sample_notice: true,
            show_tools_in_capture: screen == Screen::Tools,
            capture,
            capture_frames: 0,
            logo,
        }
    }

    fn select_tab(&mut self, index: usize, focus_tools: bool) {
        self.tab = index;
        self.change_screen(if index == 2 { Screen::Agent } else { Screen::Terminal }, focus_tools);
    }

    fn open_screen(&mut self, screen: Screen) {
        match screen {
            Screen::Agent => self.select_tab(2, true),
            Screen::Terminal if self.tab == 2 => self.select_tab(0, true),
            screen => self.change_screen(screen, true),
        }
    }

    fn open_tools_destination(&mut self, screen: Screen, tools: &egui::Response) {
        let previous = self.screen;
        self.open_screen(screen);
        if previous == self.screen {
            self.return_header_menu_focus(tools);
        }
    }

    fn change_screen(&mut self, screen: Screen, focus_tools: bool) {
        self.focus_screen |= focus_tools && self.screen != screen;
        self.screen = screen;
    }

    fn open_host(&mut self, host: &'static str, focus_tools: bool) {
        self.host = host;
        self.reveal_selected_host = true;
        self.change_screen(Screen::Hosts, focus_tools);
    }

    fn open_palette(&mut self, ctx: &egui::Context, return_focus: Option<egui::Id>) {
        egui::Popup::close_all(ctx);
        self.palette = true;
        self.focus_palette = true;
        self.palette_return_focus = return_focus;
        self.palette_result_focus = None;
    }

    fn close_palette(&mut self, ctx: &egui::Context) {
        self.palette = false;
        self.focus_screen |= self.palette_return_focus.is_none();
        ctx.request_repaint();
    }

    fn open_palette_from_shortcut(&mut self, ctx: &egui::Context) {
        let return_focus = if self.palette_return_focus.is_some() || self.focus_screen {
            self.palette_return_focus
        } else if egui::Popup::is_any_open(ctx) {
            // Closing the palette already falls back to Tools. Keep the Project opener when its menu is active.
            self.project_popup_opener
                .filter(|&id| ctx.read_response(id).is_some_and(|project| egui::Popup::is_id_open(ctx, egui::Popup::default_response_id(&project))))
        } else {
            ctx.memory(|memory| memory.focused())
        };
        self.open_palette(ctx, return_focus);
    }

    fn theme_button(&mut self, ui: &mut Ui, words: &Env) {
        let light = self.root.mode == ModeChoice::Light;
        let theme = action_button(ui, words, text(words, if light { "Dark theme" } else { "Light theme" }), true);
        if theme.clicked()
            && (theme.clicked_by(egui::PointerButton::Primary)
                || ui.input(|input| {
                    input.has_accesskit_action_request(theme.id, egui::accesskit::Action::Click)
                        || input
                            .events
                            .iter()
                            .any(|event| matches!(event, egui::Event::Key { key: Key::Enter | Key::Space, pressed: true, repeat: false, .. }))
                }))
        {
            self.root.mode = if light { ModeChoice::Dark } else { ModeChoice::Light };
            ui.ctx().request_repaint();
        }
    }

    fn return_header_menu_focus(&mut self, opener: &egui::Response) {
        // Return focus after the closing key is up so its repeat cannot reopen the menu or clear focus again.
        if self.header_menu_keys_down.contains(&true) {
            self.header_focus_after_release = Some(HeaderMenuFocus { opener: opener.id, keys_to_release: self.header_menu_keys_down });
        } else {
            self.header_focus_after_release = None;
            opener.request_focus();
        }
    }

    fn track_header_menu_keys(&mut self, input: &mut egui::RawInput) {
        if !input.focused {
            self.header_menu_keys_down.fill(false);
            self.header_focus_after_release = None;
            return;
        }

        // Keep releases and fresh presses, including those in the same batch as an old repeat.
        input.events.retain(|event| {
            let egui::Event::Key { key, pressed, .. } = event else {
                return true;
            };
            let Some(index) = HEADER_MENU_KEYS.iter().position(|menu_key| menu_key == key) else {
                return true;
            };
            self.header_menu_keys_down[index] = *pressed;
            if let Some(pending) = &mut self.header_focus_after_release {
                if pending.keys_to_release[index] && *pressed {
                    return false;
                }
                pending.keys_to_release[index] = false;
            }
            true
        });
    }

    fn restore_header_focus_after_release(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.header_focus_after_release else {
            return;
        };
        if pending.keys_to_release.contains(&true) {
            return;
        }
        let opener = pending.opener;
        self.header_focus_after_release = None;
        if self.palette || self.focus_screen {
            return;
        }
        let popup_id = ctx.read_response(opener).map(|button| egui::Popup::default_response_id(&button));
        if popup_id.is_some_and(|id| egui::Popup::is_id_open(ctx, id)) {
            return;
        }
        let focused = ctx.memory(|memory| memory.focused());
        let focused_closed_menu = focused.and_then(|id| ctx.read_response(id)).is_some_and(|focused| Some(focused.layer_id.id) == popup_id);
        if focused.is_none_or(|id| id == opener) || focused_closed_menu {
            ctx.memory_mut(|memory| memory.request_focus(opener));
        }
    }

    fn chrome(&mut self, ui: &mut Ui, open_settings: bool) {
        let words = &Env::of(ui);
        let Metrics { size, space, title, .. } = Metrics::of(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            ui.image((self.logo.id(), egui::Vec2::splat(size.control.md)));
            ui.label(RichText::new(text(words, "ShellCraft")).size(title).strong());
            ui.add_space(space.gap.section);
            let project = ui.menu_button(PROJECT, |ui| {
                let selected = ui.selectable_label(true, PROJECT).clicked();
                if selected {
                    ui.close();
                }
                actions(ui, words, &OTHER_PROJECTS);
                let _ = action(ui, words, "Add project", false);
                selected
            });
            self.project_popup_opener = Some(project.response.id);
            if project.inner == Some(true) || menu_closed_with_escape(&project.response, project.inner.is_some()) {
                self.return_header_menu_focus(&project.response);
            }
            let tools = ui.button(text(words, "Tools"));
            self.tools_id = Some(tools.id);
            let menu = egui::Popup::menu(&tools);
            let menu = if self.show_tools_in_capture { menu.open(true) } else { menu };
            let shown = menu.show(|ui| {
                for screen in Screen::NAVIGATION {
                    if action(ui, words, screen.label(), true) {
                        self.open_tools_destination(screen, &tools);
                        ui.close();
                    }
                }
                for (label, page) in [("Vault", "Vault"), ("Project profiles", "Profiles")] {
                    if action(ui, words, label, true) {
                        self.settings = page;
                        self.open_tools_destination(Screen::Settings, &tools);
                        ui.close();
                    }
                }
                if action(ui, words, "Command palette", true) {
                    self.open_palette(ui.ctx(), Some(tools.id));
                    ui.close();
                }
                ui.separator();
                for label in [
                    "New terminal",
                    "New agent tab",
                    "Connect to host",
                    "Split right",
                    "Split down",
                    "Find in terminal",
                    "Command history",
                    "Session journal",
                    "Chat bridge",
                    "Remote board",
                    "Pair a device",
                ] {
                    let _ = action(ui, words, label, false);
                }
            });
            if !self.palette && menu_closed_with_escape(&tools, shown.is_some()) {
                self.return_header_menu_focus(&tools);
            }
            ui.add_space((ui.available_width() - 900.0).min(150.0).max(space.gap.item));
            let search = ui.add_sized(
                [(ui.available_width() * 0.36).clamp(155.0, 360.0), size.button],
                egui::Button::new(text(words, "Search commands, sessions, hosts")),
            );
            if search.clicked() {
                self.open_palette(ui.ctx(), Some(search.id));
            }
            let palette_shortcut = ui.ctx().format_shortcut(&COMMAND_PALETTE_SHORTCUT);
            ui.weak(palette_shortcut.as_str());
            ui.ctx().accesskit_node_builder(search.id, |node| {
                node.set_keyboard_shortcut(palette_shortcut.as_str());
                // Native accessibility adapters can expose the shortcut as a description.
                node.set_description(palette_shortcut.as_str());
            });
            ui.horizontal_wrapped(|ui| {
                // These buttons remain in the toolbar after navigation, so focus can stay on the active control.
                if action(ui, words, "Claude 2 · 62% left", true) {
                    self.change_screen(Screen::Accounts, false);
                }
                if action(ui, words, "Build host · Swap rising", true) {
                    self.open_host("cargo-build", false);
                }
                let notifications = ui.button(text(words, "Notifications"));
                self.notifications_opener = Some(notifications.id);
                if notifications_activated(&notifications) {
                    self.notifications = true;
                    self.focus_notifications = true;
                }
                let settings = ui.button(text(words, "Settings")).on_hover_text(SETTINGS_SHORTCUT_LABEL);
                ui.ctx().accesskit_node_builder(settings.id, |node| {
                    node.set_keyboard_shortcut(SETTINGS_SHORTCUT_LABEL);
                    node.set_description(SETTINGS_SHORTCUT_LABEL);
                });
                if open_settings && self.screen != Screen::Settings {
                    settings.request_focus();
                }
                if open_settings || settings.clicked() {
                    self.change_screen(Screen::Settings, false);
                }
            });
        });
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        let words = &Env::of(ui);
        let Metrics { size, space, .. } = Metrics::of(ui.ctx());
        ScrollArea::vertical().vertical_scroll_bar_label(text(words, "Projects sidebar")).show(ui, |ui| {
            group_heading(ui, words, "Projects");
            ui.horizontal(|ui| {
                ui.strong(PROJECT);
                ui.weak(text(words, "3 rules"));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.weak(text(words, "4 sessions")));
            });
            for name in OTHER_PROJECTS {
                let _ = action(ui, words, name, false);
            }
            let _ = action(ui, words, "Add project", false);
            ui.add_space(space.gap.section);
            group_heading(ui, words, "Sessions in VectorCraft");
            for (index, label, state) in [
                (0, "cargo test on build host", "Running"),
                (1, "vectorcraft-b: git", "Idle"),
                (2, "Claude 2: fix issue 4412", "Waiting for you"),
                (3, "craft-libs", "Idle"),
            ] {
                let session = ui.selectable_label(self.tab == index, text(words, label));
                let status = text(words, state);
                ui.ctx().accesskit_node_builder(session.id, |node| node.set_description(status.as_ref()));
                reveal_keyboard_focus(&session);
                if session.clicked() {
                    // The Projects sidebar stays visible on both session screens.
                    self.select_tab(index, !session.has_focus());
                }
                ui.indent((label, "status"), |ui| ui.weak(status));
            }
            ui.add_space(space.gap.section);
            group_heading(ui, words, "Hosts");
            for (name, state) in HOSTS {
                ui.horizontal(|ui| {
                    let host = ui.button(name);
                    let status = text(words, state);
                    ui.ctx().accesskit_node_builder(host.id, |node| node.set_description(status.as_ref()));
                    reveal_keyboard_focus(&host);
                    if host.clicked() {
                        self.open_host(name, true);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.weak(status));
                });
            }
            ui.add_space(space.gap.section);
            group_heading(ui, words, "Accounts");
            for (name, value, label) in ACCOUNTS {
                let quota = ui
                    .horizontal(|ui| {
                        let account = ui.button(name);
                        let status = text(words, label);
                        ui.ctx().accesskit_node_builder(account.id, |node| node.set_description(status.as_ref()));
                        reveal_keyboard_focus(&account);
                        if account.clicked() {
                            self.open_screen(Screen::Accounts);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.colored_label(self.quota_color(ui, value), status)).inner
                    })
                    .inner;
                if let Some(value) = value {
                    let bar = egui::ProgressBar::new(value).desired_height(2.0 * size.groove).fill(self.quota_color(ui, Some(value)));
                    ui.add(bar).labelled_by(quota.id);
                }
                if value == Some(0.0) {
                    ui.colored_label(ui.visuals().error_fg_color, text(words, "Limit reached, resets 19:00"));
                }
            }
        });
    }

    fn quota_color(&self, ui: &Ui, value: Option<f32>) -> Color32 {
        self.status_colors.map_or_else(
            || ui.visuals().text_color(),
            |colors| match value {
                Some(0.0) => rgba_color(colors.bad.fg),
                Some(value) if value < 0.35 => rgba_color(colors.warn.fg),
                Some(_) => rgba_color(colors.good.fg),
                None => ui.visuals().weak_text_color(),
            },
        )
    }

    fn session_tabs(&mut self, ui: &mut Ui) -> egui::Id {
        let words = &Env::of(ui);
        let active_tab = ui
            .horizontal_wrapped(|ui| {
                let active_tab = ui
                    .scope_builder(egui::UiBuilder::new().accessibility_role(egui::accesskit::Role::TabList), |ui| {
                        ui.ctx().accesskit_node_builder(ui.unique_id(), |node| node.set_label(text(words, "Session tabs")));
                        let tabs: [_; TABS.len()] = std::array::from_fn(|index| {
                            let tab = ui.selectable_label(self.tab == index, text(words, TABS[index]));
                            if tab.clicked() {
                                self.select_tab(index, !tab.has_focus());
                            }
                            tab.id
                        });
                        for (index, id) in tabs.iter().enumerate() {
                            ui.ctx().accesskit_node_builder(*id, |node| {
                                node.set_role(egui::accesskit::Role::Tab);
                                node.clear_toggled();
                                node.set_selected(self.tab == index);
                            });
                        }
                        tabs[self.tab]
                    })
                    .inner;
                actions(ui, words, &["New tab", "Close tab", "Split right", "Split down"]);
                active_tab
            })
            .inner;
        ui.separator();
        active_tab
    }

    fn terminal(&mut self, ui: &mut Ui) {
        let words = &Env::of(ui);
        let size = ui.available_size();
        let width = (size.x - ui.spacing().item_spacing.x).max(0.0);
        ui.horizontal_top(|ui| {
            for (index, pane_width) in [width * 0.6, width * 0.4].into_iter().enumerate() {
                ui.allocate_ui_with_layout(vec2(pane_width, size.y), Layout::top_down(Align::Min), |ui| {
                    self.terminal_pane(ui, words, index, size.y);
                });
            }
        });
    }

    fn terminal_pane(&self, ui: &mut Ui, words: &Env, index: usize, height: f32) {
        let building = index == 0 && self.tab == 0;
        let (host, path, branch, sample) = if building {
            ("cargo-build", "~/lanes/vc-4412", "fix/issue-4412", BUILD_TRANSCRIPT)
        } else {
            match (index, self.tab) {
                (0, 1) => (
                    "mac",
                    "~/src/vectorcraft-b",
                    "fix/issue-4412",
                    "$ git status --short --branch\n## fix/issue-4412\n M crates/engine/src/import/svg.rs",
                ),
                (0, 3) => ("mac", "~/src/craft-libs", "main", "$ cargo check --workspace\n\n    Checking craft-ui\n    Finished dev profile"),
                _ => ("mac", "~/src/vectorcraft", "main", GIT_TRANSCRIPT),
            }
        };
        let Metrics { size, space, stroke: line, .. } = Metrics::of(ui.ctx());
        let pad = space.pad.regular;
        let stroke = if building { Stroke::new(line.thin, ui.visuals().selection.bg_fill) } else { ui.visuals().window_stroke };
        Frame::group(ui.style()).fill(ui.visuals().code_bg_color).stroke(stroke).inner_margin(pad).show(ui, |ui| {
            ui.set_min_size(vec2(ui.available_width(), (height - 2.0 * (pad + stroke.width)).max(0.0)));
            ui.horizontal_wrapped(|ui| {
                let pane_width = ui.available_width();
                ui.strong(host);
                if building {
                    ui.weak(text(words, "Shared host"));
                }
                ui.monospace(path);
                ui.monospace(branch);
                for label in ["Stop", "Split", "Pane options"] {
                    let label = text(words, label);
                    let font = egui::TextStyle::Button.resolve(ui.style());
                    let text_width = ui.painter().layout_no_wrap(label.to_string(), font.clone(), Color32::PLACEHOLDER).size().x;
                    let wrap = if text_width + 2.0 * ui.spacing().button_padding.x > pane_width {
                        ui.end_row();
                        egui::TextWrapMode::Wrap
                    } else {
                        egui::TextWrapMode::Extend
                    };
                    let button = egui::Button::new(RichText::new(label).font(font)).wrap_mode(wrap);
                    let _ = ui.add_enabled(false, button).on_disabled_hover_text(text(words, "Unavailable in this preview"));
                }
            });
            ui.separator();
            let available = ui.available_rect_before_wrap();
            if available.height() <= 0.0 {
                return;
            }
            let status = |ui: &mut Ui| {
                ui.horizontal_wrapped(|ui| {
                    if building {
                        ui.label(text(words, "Exit: running"));
                        ui.weak(text(words, "2 min 14 s · 8 jobs"));
                        ui.colored_label(ui.visuals().warn_fg_color, text(words, "Memory 71% · Swap rising"));
                    } else {
                        ui.label(text(words, "Exit 0"));
                        ui.weak(text(words, "0.04 s · 2 changed, 1 untracked"));
                    }
                });
            };
            let mut measure = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(("measure-terminal-pane-status", index))
                    .max_rect(available)
                    .layout(Layout::top_down(Align::Min))
                    .invisible()
                    .sizing_pass(),
            );
            measure.ctx().accesskit_node_builder(measure.unique_id(), |node| node.set_hidden());
            if building {
                measure.allocate_space(vec2(available.width(), size.groove));
            }
            status(&mut measure);
            let footer_height = measure.min_rect().height().clamp(0.0, available.height());
            let footer_top = available.bottom() - footer_height;
            let transcript = footer_top - space.gap.row - available.top();
            if transcript > 0.0 {
                let scrollbar = text(words, if index == 0 { "First terminal transcript" } else { "Second terminal transcript" });
                ScrollArea::vertical()
                    .id_salt((self.tab, index))
                    .min_scrolled_height(0.0)
                    .max_height(transcript)
                    .vertical_scroll_bar_label(scrollbar)
                    .show(ui, |ui| {
                        ui.colored_label(ui.visuals().hyperlink_color, RichText::new(format!("{host} {path} ({branch})")).monospace());
                        let success = self.quota_color(ui, Some(1.0));
                        for line in sample.split('\n') {
                            let color = if line.contains(" ... ok") || line.trim_start().starts_with("Compiling") {
                                success
                            } else if line.trim_start().starts_with("modified:") {
                                ui.visuals().error_fg_color
                            } else if line.trim_start().starts_with("Building") {
                                ui.visuals().hyperlink_color
                            } else {
                                ui.visuals().text_color()
                            };
                            ui.colored_label(color, RichText::new(line).monospace());
                        }
                    });
            }
            let footer_rect = egui::Rect::from_min_max(egui::pos2(available.left(), footer_top), available.max);
            let mut footer = ui.new_child(
                egui::UiBuilder::new().id_salt(("terminal-pane-status", index)).max_rect(footer_rect).layout(Layout::top_down(Align::Min)),
            );
            footer.shrink_clip_rect(footer_rect);
            if building {
                let bar = footer.add(egui::ProgressBar::new(0.77).desired_width(footer_rect.width()).desired_height(size.groove));
                footer.ctx().accesskit_node_builder(bar.id, |node| node.set_label(text(words, "Build progress")));
            }
            status(&mut footer);
            ui.advance_cursor_after_rect(available);
        });
    }

    fn accounts(&self, ui: &mut Ui) {
        let words = &Env::of(ui);
        heading(ui, text(words, "Accounts and usage"), 1);
        ui.weak(text(words, "Sample usage · Last poll 14:46"));
        actions(ui, words, &["Add account", "Add provider", "Refresh"]);
        ui.columns(2, |cols| {
            let [left, right] = cols else { return };
            for (provider, choices, entries) in
                [("Anthropic", "In order", &ACCOUNTS[..3]), ("OpenAI", "Balanced", &ACCOUNTS[3..5]), ("Google", "First account only", &ACCOUNTS[5..])]
            {
                card(left, provider, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let rotation = ui.label(text(words, "Rotation"));
                        ui.add_enabled_ui(false, |ui| {
                            let menu = egui::ComboBox::from_id_salt(provider).selected_text(text(words, choices)).show_ui(ui, |ui| {
                                for label in ["In order", "Balanced", "First account only"] {
                                    ui.label(text(words, label));
                                }
                            });
                            menu.response.labelled_by(rotation.id);
                        });
                    });
                    for &(name, value, label) in entries {
                        ui.push_id(name, |ui| {
                            ui.strong(name);
                            if let Some(value) = value {
                                ui.columns(2, |meters| {
                                    meter(&mut meters[0], format!("{} · {}", text(words, "5-hour limit"), text(words, label)), value);
                                    meter(&mut meters[1], format!("{} · {}", text(words, "Weekly limit"), text(words, "59% left")), 0.59);
                                });
                                if value == 0.0 {
                                    ui.colored_label(ui.visuals().error_fg_color, text(words, "Limit reached · Resets 19:00"));
                                } else {
                                    ui.weak(text(words, "Available"));
                                }
                            } else {
                                ui.weak(text(words, label));
                            }
                            actions(ui, words, &["Account options", "Open session"]);
                        });
                    }
                    let _ = action(ui, words, "Add provider account", false);
                });
            }
            card(right, text(words, "Upcoming resets"), |ui| {
                ui.label("19:00 · Claude 1, Claude 2");
                ui.label(format!("{} 03:00 · Codex 2", text(words, "Sunday")));
                ui.label(format!("{} 09:00 · {}", text(words, "Tuesday"), text(words, "Weekly reset")));
            });
            card(right, text(words, "Project pins"), |ui| {
                for (project, account, fallback) in [
                    (PROJECT, "Claude 2", "Claude 1, Codex 1"),
                    ("craft-libs", "Codex 1", "Codex 2"),
                    ("shellcraft", "Claude 1", "Claude 2, Gemini 1"),
                ] {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(project);
                        ui.label(account);
                        ui.weak(fallback);
                        let _ = action(ui, words, "Pin account", false);
                    });
                }
                actions(ui, words, &["Default account", "Fallback order"]);
            });
            card(right, text(words, "Sessions by account"), |ui| {
                for session in ["Claude 2 · Fix issue 4412", "Claude 2 · Docs", "Codex 1 · Review", "Codex 2 · Craft Libs"] {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(text(words, session));
                        let _ = action(ui, words, "Open", false);
                    });
                }
            });
        });
    }

    fn hosts(&self, ui: &mut Ui) {
        let words = &Env::of(ui);
        heading(ui, text(words, "Hosts and lanes"), 1);
        if self.host != "cargo-build" {
            card(ui, self.host, |ui| {
                if let Some((_, state)) = HOSTS.iter().find(|(host, _)| *host == self.host) {
                    ui.label(text(words, state));
                }
                actions(ui, words, &["Connect to host", "Open lane"]);
            });
        }
        card(ui, "cargo-build", |ui| {
            ui.weak(text(words, "Shared build host · Ubuntu 24.04 · Online"));
            ui.columns(4, |cols| {
                for (col, (label, amount, value)) in cols.iter_mut().zip([
                    ("Load", "11.2 / 16", 0.70),
                    ("Memory", "45.1 / 62.8 GiB", 0.72),
                    ("Swap", "1.2 / 8.0 GiB", 0.15),
                    ("Disk", "812 / 1024 GiB", 0.79),
                ]) {
                    let metric = col.strong(text(words, label));
                    col.label(text(words, amount));
                    col.add(egui::ProgressBar::new(value)).labelled_by(metric.id);
                }
            });
            ui.colored_label(ui.visuals().warn_fg_color, text(words, "Memory available is under 20% while swap rises."));
            actions(ui, words, &["Show processes", "Refresh", "Add host"]);
        });
        ui.columns(2, |cols| {
            let [left, right] = cols else { return };
            card(left, text(words, "Cargo jobs by lane folder"), |ui| {
                for (folder, machine, job, resource) in [
                    ("~/lanes/vc-4412", "mac", "cargo test", "640% CPU · 6.1 GiB"),
                    ("~/lanes/vc-4398", "mac2", "cargo clippy", "380% CPU · 3.4 GiB"),
                    ("~/lanes/cl-4401", "windows", "cargo xtask ci", "410% CPU · 7.9 GiB"),
                    ("~/lanes/sc-12", "mac", "cargo check --workspace", "120% CPU · 1.8 GiB"),
                ] {
                    ui.horizontal_wrapped(|ui| {
                        ui.monospace(folder);
                        ui.label(machine);
                        ui.monospace(job);
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.weak(text(words, resource));
                        let _ = action(ui, words, "Stop job", false);
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    ui.monospace("~/lanes/vc-4377");
                    ui.weak(text(words, "Run ended 13:20"));
                    let _ = action(ui, words, "Remove folders", false);
                });
            });
            card(right, text(words, "Machines"), |ui| {
                for (name, label) in [("mac", "This device"), ("mac2", "Online"), ("windows", "Online"), ("windows3", "Offline")] {
                    ui.horizontal(|ui| {
                        ui.strong(name);
                        ui.label(text(words, label));
                    });
                }
                actions(ui, words, &["Open lane", "Claim lane", "Release claim"]);
            });
        });
    }

    fn agent(&self, ui: &mut Ui) {
        let words = &Env::of(ui);
        heading(ui, text(words, "Agent session"), 1);
        ui.label("Claude 2 · ~/src/vectorcraft-b · fix/issue-4412");
        actions(ui, words, &["Hand off", "Session options"]);
        ui.columns(2, |cols| {
            let [left, right] = cols else { return };
            card(left, text(words, "Conversation"), |ui| {
                ui.label(text(words, "Fix the SVG import so nested use elements keep their transform."));
                ui.label(text(words, "The importer drops the transform on the second level of use."));
                ui.separator();
                ui.strong(text(words, "Ran on build host · Exit 101"));
                ui.monospace("cargo test -p vectorcraft-engine svg_nested_use");
                actions(ui, words, &["View output", "View diff"]);
                ui.separator();
                ui.label(text(words, "Claude 1 reached its limit. This sample session continues on Claude 2."));
                actions(ui, words, &["Account details", "Keep on Claude 2"]);
                ui.separator();
                let running = ui.strong(text(words, "Running on build host"));
                ui.monospace("cargo test -p vectorcraft-engine --test import_fuzz");
                ui.add(egui::ProgressBar::new(0.77)).labelled_by(running.id);
                ui.separator();
                ui.strong(text(words, "Approve this command?"));
                ui.monospace("git push -u origin fix/issue-4412");
                actions(ui, words, &["Approve once", "Always for this project", "Deny"]);
                let mut sample = String::new();
                let message = egui::TextEdit::multiline(&mut sample).hint_text(text(words, "Message the agent"));
                ui.add_enabled(false, message).accessible_name(text(words, "Message the agent"));
                actions(ui, words, &["Attach", "Send"]);
            });
            card(right, text(words, "This session"), |ui| {
                ui.label("Claude 2");
                meter(ui, text(words, "62% left"), 0.62);
                meter(ui, text(words, "Weekly · 59% left"), 0.59);
                ui.weak(text(words, "Claude 1 resets at 19:00"));
                ui.label(text(words, "Rules in force"));
                ui.monospace(format!("AGENTS.md · CLAUDE.md · {}", text(words, "Project profile")));
                ui.label(text(words, "Recent commands"));
                ui.monospace("cargo test -p vectorcraft-engine");
            });
        });
    }

    fn settings(&mut self, ui: &mut Ui) {
        let words = &Env::of(ui);
        heading(ui, text(words, self.settings), 1);
        match self.settings {
            "Vault" => self.vault(ui),
            "Profiles" => project_profile(ui, words),
            "Appearance" => {
                self.theme_button(ui, words);
                actions(ui, words, &["Interface font", "Terminal font", "Font size"]);
            }
            "Keys and shortcuts" => self.shortcut_settings(ui),
            "Accounts" => self.accounts(ui),
            "Hosts" => self.hosts(ui),
            "Privacy" => actions(ui, words, &["Clear session history", "Export local data", "Diagnostic reports"]),
            _ => actions(ui, words, &["Default shell", "Default working folder", "Restore tabs on launch"]),
        }
    }

    fn shortcut_settings(&mut self, ui: &mut Ui) {
        let words = &Env::of(ui);
        let Metrics { size, space, .. } = Metrics::of(ui.ctx());
        let search = text(words, "Search shortcuts");
        let query = egui::TextEdit::singleline(&mut self.shortcut_filter).desired_width(size.length.field.sm).hint_text(search.clone());
        field(ui, query).accessible_name(search);
        ui.add_space(space.gap.item);

        let query = self.shortcut_filter.trim().to_lowercase();
        let palette_shortcut = ui.ctx().format_shortcut(&COMMAND_PALETTE_SHORTCUT);
        let shortcuts = [
            (text(words, "Open or close the command palette"), Cow::Owned(palette_shortcut)),
            (text(words, "Open settings"), Cow::Borrowed(SETTINGS_SHORTCUT_LABEL)),
            (text(words, "Move through command palette results"), text(words, "Up / Down")),
            (text(words, "Run a command palette result"), text(words, "Enter")),
            (text(words, "Close the command palette"), text(words, "Escape")),
        ];
        let mut matches =
            shortcuts.into_iter().filter(|(action, keys)| action.to_lowercase().contains(&query) || keys.to_lowercase().contains(&query)).peekable();
        if matches.peek().is_some() {
            egui::Grid::new("preview-shortcuts").striped(true).show(ui, |ui| {
                for (action, keys) in matches {
                    ui.label(action);
                    ui.monospace(keys);
                    ui.end_row();
                }
            });
        } else {
            let empty = ui.label(text(words, "No matching shortcuts"));
            ui.ctx().accesskit_node_builder(empty.id, |node| node.set_live(egui::accesskit::Live::Polite));
        }
        ui.add_space(space.gap.item);
        actions(ui, words, &["Edit shortcut", "Reset shortcuts"]);
    }

    fn show_notifications(&mut self, ctx: &egui::Context, dismiss_on_escape: bool) {
        let words = &Env::of_root(ctx);
        let button_size = egui::Vec2::splat(Metrics::of(ctx).size.button);
        let window = egui::Window::new(text(words, "Notifications")).collapsible(false).resizable(!self.notifications_collapsed).show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                let toggle = if self.notifications_collapsed { "Show" } else { "Hide" };
                let toggle = ui.add(egui::Button::new(text(words, toggle)).min_size(button_size));
                if notifications_activated(&toggle) {
                    self.notifications_collapsed = !self.notifications_collapsed;
                }

                let close = ui.add(egui::Button::new(text(words, "Close")).min_size(button_size)).accessible_name(text(words, "Close window"));
                let escape = dismiss_on_escape
                    && !self.palette
                    && !egui::Popup::is_any_open(ctx)
                    && ctx.memory(|memory| {
                        // Escape clears keyboard focus before the controls are drawn.
                        let focused = memory.focused();
                        [toggle.id, close.id].into_iter().any(|id| focused == Some(id) || focused.is_none() && memory.had_focus_last_frame(id))
                    })
                    && ui.input(|input| {
                        input.focused
                            && input.events.iter().any(|event| {
                                matches!(event, egui::Event::Key { key: Key::Escape, pressed: true, repeat: false, modifiers, .. } if !modifiers.any())
                            })
                    });
                if notifications_activated(&close) || escape {
                    self.notifications = false;
                    self.focus_notifications = false;
                    if let Some(opener) = self.notifications_opener {
                        ctx.memory_mut(|memory| memory.request_focus(opener));
                    }
                    ctx.request_repaint();
                } else if self.focus_notifications && !self.palette && !ui.is_sizing_pass() {
                    close.request_focus();
                    self.focus_notifications = false;
                }
            });
            if !self.notifications_collapsed {
                ui.label(text(words, "No live notifications in this preview."));
            }
        });
        if let Some(window) = window
            && self.palette
        {
            hide_from_accessibility(ctx, window.response.id);
        }
    }

    fn vault_item_categories(&mut self, ui: &mut Ui, words: &Env, group: egui::Id) {
        use egui::accesskit::{Action, ActionRequest, Role, Toggled, TreeId};

        let parent = ui.unique_id();
        let accessible = ui.ctx().has_accesskit_node(parent);
        if accessible {
            ui.ctx().register_accesskit_parent(group, parent);
            ui.ctx().accesskit_node_builder(group, |node| {
                node.set_role(Role::RadioGroup);
                node.set_label(text(words, "Item type"));
            });
        }

        let previous_focus = ui.memory(egui::Memory::focused);
        // An AT-focused unchecked choice is the only stop until focus leaves the group.
        let tab_stop = self.vault_category_ids.and_then(|ids| ids.iter().position(|id| Some(*id) == previous_focus)).unwrap_or(self.vault_category);
        let choices: [_; VAULT_FILTERS.len()] = std::array::from_fn(|index| {
            let sense = if index == tab_stop { egui::Sense::click() } else { egui::Sense::CLICK };
            ui.add(egui::Button::selectable(index == self.vault_category, text(words, VAULT_FILTERS[index].0)).sense(sense))
        });
        self.vault_category_ids = Some(choices.each_ref().map(|choice| choice.id));
        if !self.palette && !egui::Popup::is_any_open(ui.ctx()) && !ui.is_sizing_pass() {
            let focused = choices[tab_stop].has_focus().then_some(tab_stop);
            // egui reports Enter, Space, and AccessKit activation through clicked().
            let explicit_click = choices.iter().position(|choice| {
                choice.clicked_by(egui::PointerButton::Primary)
                    || (choice.clicked() && ui.input(|input| input.has_accesskit_action_request(choice.id, Action::Click)))
            });
            let selected = explicit_click
                .or_else(|| focused.and_then(|index| vault_category_arrow(ui, index)))
                .or_else(|| choices.iter().position(egui::Response::clicked));
            let latest_accessible_focus = ui.input(|input| {
                input.events.iter().rev().find_map(|event| {
                    let egui::Event::AccessKitActionRequest(ActionRequest {
                        action: Action::Focus,
                        target_tree: TreeId::ROOT,
                        target_node,
                        data: None,
                    }) = event
                    else {
                        return None;
                    };
                    Some(*target_node)
                })
            });
            let requested = latest_accessible_focus.and_then(|id| choices.iter().position(|choice| choice.id.accesskit_id() == id));
            if let Some(target) = selected.or(requested).or(focused) {
                let choice = &choices[target];
                ui.memory_mut(|memory| {
                    if selected.is_some() {
                        memory.move_focus(egui::FocusDirection::None);
                    }
                    memory.request_focus_with_filter(
                        choice.id,
                        egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() },
                    );
                });
                reveal_keyboard_focus(choice);
                if target != tab_stop || selected.is_some_and(|index| index != self.vault_category) {
                    // Register the new tab stop before the next keyboard event can traverse the group.
                    ui.ctx().request_discard("Vault category focus changed");
                    ui.ctx().request_repaint();
                }
            }
            if let Some(selected) = selected {
                self.vault_category = selected;
            }
        }

        if accessible {
            for (index, choice) in choices.iter().enumerate() {
                ui.ctx().accesskit_node_builder(choice.id, |node| {
                    node.set_role(Role::RadioButton);
                    node.add_action(Action::Focus);
                    node.set_toggled(if index == self.vault_category { Toggled::True } else { Toggled::False });
                });
                ui.ctx().register_accesskit_parent(choice.id, group);
            }
            let category_nodes = choices.map(|choice| choice.id.accesskit_id());
            // Move just the accessibility nodes. The choices still wrap alongside the text filter and Add item.
            ui.ctx().accesskit_node_builder(group, |node| node.set_children(category_nodes.to_vec()));
            ui.ctx().accesskit_node_builder(parent, |node| {
                let children: Vec<_> = node.children().iter().copied().filter(|child| !category_nodes.contains(child)).collect();
                node.set_children(children);
            });
        }
    }

    fn vault(&mut self, ui: &mut Ui) {
        let words = &Env::of(ui);
        let size = Metrics::of(ui.ctx()).size;
        let items = |left: &mut Ui| {
            card(left, text(words, "Vault sync"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(text(words, "Sample cloud vault"));
                    ui.weak(text(words, "Synced 14:45 · 142 items · 3 devices"));
                });
                actions(ui, words, &["Lock now", "Sync now", "Recovery key"]);
            });
            card(left, text(words, "Items"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    let filter = egui::TextEdit::singleline(&mut self.vault_filter).desired_width(size.length.field.sm);
                    let filter = field(ui, filter.hint_text(text(words, "Filter items"))).accessible_name(text(words, "Filter items"));
                    reveal_keyboard_focus(&filter);
                    let group = ui.make_persistent_id("vault-item-type");
                    self.vault_item_categories(ui, words, group);
                    let _ = action(ui, words, "Add item", false);
                });
                let query = self.vault_filter.to_ascii_lowercase();
                let (category_label, category) = VAULT_FILTERS[self.vault_category];
                let mut matches = [
                    ("cargo-build", "SSH host", "Shared build host"),
                    ("build-host", "SSH key", "Ed25519"),
                    ("build-host-monitor", "SSH key", "Read-only metrics"),
                    ("github-deploy", "SSH key", "Ed25519"),
                    ("Anthropic API", "API key", "••••••••3f9a"),
                    ("OpenAI API", "API key", "••••••••b21c"),
                    ("Gemini API", "API key", "••••••••7Qe0"),
                ]
                .into_iter()
                .filter(|(name, kind, _)| (category.is_empty() || category == *kind) && name.to_ascii_lowercase().contains(&query))
                .peekable();
                let parent = ui.unique_id();
                if ui.ctx().has_accesskit_node(parent) {
                    let count = matches.clone().count() as u64;
                    let summary = if count == 0 {
                        text(words, "No matching items").into_owned()
                    } else {
                        let result = words.view().counted(Counted::new("vault.matchingItems", "{n} matching item", "{n} matching items"), count);
                        format!("{}. {result}", text(words, category_label))
                    };
                    let status = ui.make_persistent_id("vault-item-results");
                    ui.ctx().register_accesskit_parent(status, parent);
                    ui.ctx().accesskit_node_builder(status, |node| {
                        node.set_role(egui::accesskit::Role::Status);
                        node.set_label(summary);
                        node.set_live(egui::accesskit::Live::Polite);
                        node.set_live_atomic();
                    });
                }
                if matches.peek().is_none() {
                    let empty = ui.label(text(words, "No matching items"));
                    hide_from_accessibility(ui.ctx(), empty.id);
                    return;
                }
                egui::Grid::new("vault-items").striped(true).min_row_height(size.control.md).show(ui, |ui| {
                    for label in ["Name", "Type", "Details", "Actions"] {
                        ui.strong(text(words, label));
                    }
                    ui.end_row();
                    for (name, kind, detail) in matches {
                        ui.label(name);
                        ui.label(text(words, kind));
                        ui.monospace(text(words, detail));
                        ui.horizontal(|ui| {
                            for label in ["Show", "Copy"] {
                                let button = egui::Button::new(text(words, label)).wrap_mode(egui::TextWrapMode::Extend);
                                ui.add_enabled(false, button).on_disabled_hover_text(text(words, "Unavailable in this preview"));
                            }
                        });
                        ui.end_row();
                    }
                });
            });
            card(left, text(words, "Devices"), |ui| {
                for (host, state) in &HOSTS[1..] {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(*host);
                        ui.weak(text(words, state));
                        let _ = action(ui, words, "Remove device", false);
                    });
                }
                actions(ui, words, &["Enroll a device", "Lock with the screen", "Auto-lock: 15 minutes"]);
            });
        };
        split(ui, items, |right| {
            project_profile(right, words);
            card(right, text(words, "Synced with each device"), |ui| {
                ui.label(text(words, "Login sessions"));
                ui.label(text(words, "Project memory"));
            });
        });
    }

    fn command_palette(&mut self, ctx: &egui::Context) {
        let words = &Env::of_root(ctx);
        let mut selection = None;
        let mut result_focus = None;
        let screen = ctx.content_rect().size();
        let Metrics { size, space, .. } = Metrics::of(ctx);
        let id = egui::Id::unique("command-palette");
        let area = egui::Modal::default_area(id).accessible_name(text(words, "Command palette"));
        let dialog = egui::Modal::new(id).area(area).show(ctx, |ui| {
            ui.set_width(size.dialog.least.min((screen.x - space.inset.screen).max(0.0)));
            ui.horizontal_wrapped(|ui| {
                heading(ui, text(words, "Command palette"), 2);
                if ui.button(text(words, "Close")).clicked() {
                    ui.close();
                }
            });
            let filter = egui::TextEdit::singleline(&mut self.filter)
                .id(palette_search_id())
                .desired_width(f32::INFINITY)
                .hint_text(text(words, "Search commands"))
                .return_key(None);
            let input = field(ui, filter);
            let query_focused = input.has_focus() && !input.gained_focus() && !self.focus_palette;
            if self.focus_palette {
                input.request_focus();
                self.focus_palette = false;
            }
            let submit = query_focused && {
                let has_preedit = egui::TextEdit::load_state(ctx, input.id).is_some_and(|state| state.preedit().is_some());
                ui.input_mut(|keys| {
                    let Some(enter) = keys.events.iter().position(|event| {
                        matches!(event, egui::Event::Key { key: Key::Enter, pressed: true, repeat: false, modifiers, .. } if *modifiers == egui::Modifiers::NONE)
                    }) else {
                        return false;
                    };
                    // Backward traversal can leave focus on the query until the next pass.
                    let earlier_tab = keys.events[..enter].iter().any(is_traversal_tab);
                    let composing = has_preedit || keys.events.iter().any(|event| matches!(event, egui::Event::Ime(_)));
                    let later_edit = keys.events[enter + 1..].iter().any(|event| match event {
                        egui::Event::Text(_)
                        | egui::Event::Paste(_)
                        | egui::Event::MiddleClickPaste { .. }
                        | egui::Event::Cut
                        | egui::Event::AccessKitActionRequest(_) => true,
                        egui::Event::Key { key, pressed: true, .. } => *key != Key::Enter,
                        _ => false,
                    });
                    keys.events.remove(enter);
                    self.palette_submit_held = keys.key_down(Key::Enter);
                    !earlier_tab && !composing && !later_edit
                })
            };
            input.accessible_name(text(words, "Search commands"));
            ui.separator();
            ScrollArea::vertical().max_height(screen.y * 0.65).vertical_scroll_bar_label(text(words, "Command palette results")).show(ui, |ui| {
                let query = self.filter.trim().to_lowercase();
                let project_commands = "For vectorcraft";
                let sessions = "Sessions";
                let general = "General";
                let commands = [
                    (project_commands, "Run on build host: tests of changed crates", None),
                    (project_commands, "Run on build host: clippy on changed crates", None),
                    (project_commands, "Run on build host: cargo xtask ci", None),
                    (project_commands, "Run on build host: fmt check", None),
                    (project_commands, "New agent tab with project account", None),
                    (sessions, "Switch to cargo test (build host)", Some(PaletteAction::Tab(0))),
                    (sessions, "Switch to agent session", Some(PaletteAction::Tab(2))),
                    ("Host maintenance", "Remove host folders of ended run", None),
                    (general, "Split pane right", None),
                    (general, "Split pane down", None),
                    (general, "Open settings", Some(PaletteAction::Screen(Screen::Settings))),
                    (general, "Open accounts", Some(PaletteAction::Screen(Screen::Accounts))),
                    (general, "Open hosts and lanes", Some(PaletteAction::Screen(Screen::Hosts))),
                ];
                let command_labels = commands.into_iter().map(|(group, label, action)| (group, text(words, label), action));
                // These two tabs already have explicit commands. Keep the Agent tab label searchable there.
                let tabs = TABS
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| !matches!(index, 0 | 2))
                    .map(|(index, label)| ("Other session tabs", text(words, label), Some(PaletteAction::Tab(index))));
                let agent_session_alias = text(words, TABS[2]).to_lowercase();
                let hosts = HOSTS.into_iter().map(|(host, _)| ("Hosts", Cow::Borrowed(host), Some(PaletteAction::Host(host))));
                let mut displayed_group = None;
                let mut submitted_match = None;
                let mut multiple_enabled_matches = false;
                for (group, label, command) in command_labels.chain(tabs).chain(hosts) {
                    let agent_alias_matches = matches!(command, Some(PaletteAction::Tab(2))) && agent_session_alias.contains(&query);
                    if label.to_lowercase().contains(&query) || agent_alias_matches {
                        if displayed_group != Some(group) {
                            let title = ui.add(egui::Label::new(RichText::new(text(words, group)).strong()).selectable(false));
                            mark_heading(ui, &title, 3);
                            displayed_group = Some(group);
                        }
                        let result = action_button(ui, words, label, command.is_some());
                        if result.has_focus() {
                            result_focus = Some(result.id);
                            if self.palette_result_focus != result_focus {
                                result.scroll_to_me(None);
                            }
                        }
                        if result.clicked() {
                            selection = command;
                        } else if submit && let Some(command) = command {
                            multiple_enabled_matches |= submitted_match.replace(command).is_some();
                        }
                    }
                }
                if submit && selection.is_none() && !multiple_enabled_matches {
                    selection = submitted_match;
                }
                if displayed_group.is_none() {
                    let message = ui.label(text(words, "No matching commands, sessions, or hosts"));
                    ctx.accesskit_node_builder(message.id, |node| node.set_live(egui::accesskit::Live::Polite));
                }
            });
        });
        self.palette_result_focus = result_focus;
        ctx.accesskit_node_builder(id, |node| node.set_modal());
        if dialog.should_close() || selection.is_some() {
            self.close_palette(ctx);
        }
        match selection {
            Some(PaletteAction::Screen(screen)) => self.open_screen(screen),
            Some(PaletteAction::Tab(index)) => self.select_tab(index, true),
            Some(PaletteAction::Host(host)) => self.open_host(host, true),
            None => {}
        }
    }
}

/// Hides the node `id` and everything under it from assistive technology. egui keeps the pointer and the keyboard inside
/// a modal, and what is behind it stays in the accessibility tree.
fn hide_from_accessibility(ctx: &egui::Context, id: egui::Id) {
    ctx.accesskit_node_builder(id, |node| node.set_hidden());
}

fn project_profile(ui: &mut Ui, words: &Env) {
    card(ui, text(words, "Project profile"), |ui| {
        ui.strong(PROJECT);
        ui.label(text(words, "Rules files"));
        for file in ["AGENTS.md".into(), "CLAUDE.md".into(), text(words, "Project rules")] {
            ui.horizontal_wrapped(|ui| {
                ui.monospace(file);
                ui.weak(text(words, "Healthy"));
                let _ = action(ui, words, "Remove rules file", false);
            });
        }
        let _ = action(ui, words, "Add rules file", false);
        ui.label(text(words, "Environment"));
        let row = Metrics::of(ui.ctx()).size.control.md;
        egui::Grid::new("profile-env").min_row_height(row).show(ui, |ui| {
            for (name, value) in
                [("CRAFT_FONTS_DIR", "../craft-fonts"), ("CARGO_BUILD_JOBS", "4"), ("RUST_BACKTRACE", "1"), ("ANTHROPIC_API_KEY", "••••••••")]
            {
                ui.monospace(name);
                ui.monospace(value);
                let _ = action(ui, words, "Remove variable", false);
                ui.end_row();
            }
        });
        let _ = action(ui, words, "Add variable", false);
        ui.separator();
        actions(ui, words, &["Default host: cargo-build", "Default account: Claude 2", "Fallback order"]);
        ui.weak("1. Claude 1 · 2. Codex 1");
        actions(ui, words, &["Add fallback account", "Save profile", "Discard"]);
    });
}

impl eframe::App for Preview {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.track_header_menu_keys(input);
        self.restore_header_focus_after_release(ctx);
        if input.focused
            && self.screen == Screen::Settings
            && self.settings == "Vault"
            && !self.palette
            && !egui::Popup::is_any_open(ctx)
            && input.events.iter().any(is_traversal_tab)
            && self.vault_category_ids.is_some_and(|ids| ctx.memory(|memory| ids.iter().any(|id| memory.has_focus(*id))))
        {
            // Honor Tab before egui can replace it with a spatial move in the same event batch.
            input.events.retain(|event| vault_category_step(event).is_none());
        }
        self.palette_submit_held &= input.focused;
        let query_id = palette_search_id();
        let palette_focused = self.palette && input.focused;
        let query_focused = palette_focused && ctx.memory(|memory| memory.has_focus(query_id));
        let composing = query_focused
            && (egui::TextEdit::load_state(ctx, query_id).is_some_and(|state| state.preedit().is_some())
                || input.events.iter().any(|event| matches!(event, egui::Event::Ime(_))));
        let arrow_navigation = palette_focused
            && !composing
            && input
                .events
                .iter()
                .rfind(|event| is_palette_arrow(event))
                .is_some_and(|event| !query_focused || matches!(event, egui::Event::Key { key: Key::ArrowDown, .. }));
        if arrow_navigation {
            // Cardinal focus is finalized after this pass. Repaint to reveal the focused result.
            ctx.request_repaint();
        }
        if query_focused && arrow_navigation {
            // Let egui move from the search field into the result list. During composition the text field keeps its arrows.
            ctx.memory_mut(|memory| {
                if let Some(mut filter) = memory.focus_lock_filter() {
                    filter.vertical_arrows = false;
                    memory.set_focus_lock_filter(query_id, filter);
                }
            });
        }
        let mut query_has_traversal = query_focused && input.events.iter().any(is_traversal_tab);
        if self.palette_submit_held || query_has_traversal || arrow_navigation {
            let mut before_tab = true;
            let mut after_backward_tab = false;
            // Read traversal order before egui consumes Tab. Backward focus can be deferred.
            input.events.retain(|event| match event {
                egui::Event::Key { key: Key::Enter, pressed, modifiers, .. }
                    if self.palette_submit_held
                        || ((arrow_navigation || (query_has_traversal && (before_tab || after_backward_tab)))
                            && *pressed
                            && *modifiers == egui::Modifiers::NONE) =>
                {
                    self.palette_submit_held = *pressed;
                    !*pressed
                }
                egui::Event::Key { modifiers, .. } if is_traversal_tab(event) => {
                    before_tab = false;
                    after_backward_tab |= modifiers.shift_only();
                    true
                }
                egui::Event::WindowFocused(false) => {
                    self.palette_submit_held = false;
                    query_has_traversal = false;
                    true
                }
                _ => true,
            });
        }
        // Restore focus before egui handles keyboard traversal for this pass.
        let return_focus = if self.focus_screen { self.tools_id } else { self.palette_return_focus };
        if !self.palette
            && let Some(id) = return_focus
            && ctx.memory(|memory| memory.top_modal_layer().is_none())
        {
            ctx.memory_mut(|memory| memory.request_focus(id));
            self.palette_return_focus = None;
            self.focus_screen = false;
        }
        let _ = frame::take_output(ctx);
        frame::set_input(ctx, FrameInput::new(self.root.clone()));
        if self.applied_mode == Some(self.root.mode) {
            return;
        }
        let appearance = self.root.appearance(ctx);
        let tokens = craft::theme::resolve_sized(&self.theme, appearance, None, &self.root.sizes).tokens;
        let (colors, typography) = (tokens.color, tokens.typography);
        let metrics = Metrics { size: tokens.size, space: tokens.space, stroke: tokens.stroke, title: typography.body_large.size };
        self.status_colors = Some(colors.status);
        let theme = if appearance.mode == Mode::Light { egui::Theme::Light } else { egui::Theme::Dark };
        ctx.set_theme(theme);
        ctx.style_mut_of(theme, |style| {
            let visuals = &mut style.visuals;
            visuals.panel_fill = rgba_color(colors.surface.background);
            visuals.window_fill = rgba_color(colors.surface.panel);
            visuals.extreme_bg_color = rgba_color(colors.surface.sunken);
            visuals.faint_bg_color = rgba_color(colors.surface.chrome);
            visuals.code_bg_color = rgba_color(colors.data.scope);
            visuals.selection.bg_fill = rgba_color(colors.accent.strong);
            visuals.selection.stroke.color = rgba_color(colors.text.on_strong);
            visuals.hyperlink_color = rgba_color(colors.accent.text);
            visuals.warn_fg_color = rgba_color(colors.status.warn.fg);
            visuals.error_fg_color = rgba_color(colors.status.bad.fg);
            visuals.window_stroke.color = rgba_color(colors.line.border);
            visuals.weak_text_color = Some(rgba_color(colors.text.muted));
            // `line.border` is for containers and separators. egui draws a widget that has the keyboard as active, and
            // gives a button at rest an outline of zero width: its label identifies it.
            for (widgets, fill, edge) in [
                (&mut visuals.widgets.noninteractive, colors.surface.background, colors.line.border),
                (&mut visuals.widgets.inactive, colors.surface.control, colors.line.control_edge),
                (&mut visuals.widgets.hovered, colors.state.hover, colors.line.control_edge),
                (&mut visuals.widgets.active, colors.state.pressed, colors.line.focus),
                (&mut visuals.widgets.open, colors.state.selected, colors.line.control_edge),
            ] {
                widgets.bg_fill = rgba_color(fill);
                widgets.weak_bg_fill = rgba_color(fill);
                widgets.fg_stroke.color = rgba_color(colors.text.normal);
                widgets.bg_stroke.color = rgba_color(edge);
            }
            visuals.widgets.active.bg_stroke.width = metrics.stroke.focus;
            for (role, token) in [
                (egui::TextStyle::Small, typography.caption),
                (egui::TextStyle::Body, typography.body),
                (egui::TextStyle::Button, typography.label),
                (egui::TextStyle::Heading, typography.heading),
                (egui::TextStyle::Monospace, typography.mono),
            ] {
                if let Some(font) = style.text_styles.get_mut(&role) {
                    font.size = token.size;
                }
            }
            style.spacing.item_spacing = vec2(metrics.space.gap.inline, metrics.space.gap.row);
            style.spacing.interact_size.y = metrics.size.control.md;
            let scroll = &mut style.spacing.scroll;
            scroll.bar_width = scroll.bar_width.max(MIN_CONTROL_TARGET);
            // Match the thumb to its full pointer target before hover.
            scroll.floating_width = scroll.bar_width;
            scroll.floating_allocated_width = scroll.floating_allocated_width.max(scroll.bar_width);
        });
        ctx.data_mut(|data| data.insert_temp(Metrics::id(), metrics));
        self.applied_mode = Some(self.root.mode);
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let workspace_shortcuts = !self.palette && !egui::Popup::is_any_open(&ctx);
        let open_settings = workspace_shortcuts && ctx.input_mut(consume_settings_shortcut);
        if ctx.input_mut(consume_palette_shortcut) {
            if self.palette {
                self.close_palette(&ctx);
            } else {
                self.open_palette_from_shortcut(&ctx);
            }
        }

        let Metrics { size, space, .. } = Metrics::of(&ctx);
        let chrome_frame = Frame::new().fill(ui.visuals().faint_bg_color).inner_margin(space.pad.control).stroke(ui.visuals().window_stroke);
        egui::Panel::top("chrome").frame(chrome_frame).show(ui, |ui| self.chrome(ui, open_settings && !self.palette));
        egui::Panel::bottom("status").frame(chrome_frame).show(ui, |ui| {
            let words = &Env::of(ui);
            ui.horizontal_wrapped(|ui| {
                ui.strong(text(words, "UI preview"));
                ui.label(text(words, "Sample data"));
                ui.separator();
                let page = ui.label(text(words, self.screen.label()));
                ctx.accesskit_node_builder(page.id, |node| node.set_live(egui::accesskit::Live::Polite));
                ui.separator();
                ui.monospace(PROJECT);
                ui.weak(text(words, "3 rules"));
                ui.label(text(words, "Host: cargo-build"));
                ui.weak(text(words, "Online"));
                ui.label(text(words, "Claude 2 · 62% left"));
                ui.colored_label(ui.visuals().warn_fg_color, text(words, "Coordination: 2 urgent"));
                let status = text(words, "Backends unavailable");
                let font = egui::TextStyle::Body.resolve(ui.style());
                let status_width = ui.painter().layout_no_wrap(status.to_string(), font, Color32::PLACEHOLDER).size().x;
                if status_width <= ui.available_size_before_wrap().x {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.weak(status));
                } else {
                    ui.end_row();
                    ui.add(egui::Label::new(RichText::new(status).weak()).wrap_mode(egui::TextWrapMode::Extend));
                }
            });
        });
        if matches!(self.screen, Screen::Terminal | Screen::Agent) {
            egui::Panel::left("projects").exact_size(size.dock.column).resizable(false).frame(chrome_frame).show(ui, |ui| self.sidebar(ui));
        }
        if self.screen == Screen::Settings {
            egui::Panel::left("settings-nav").exact_size(size.popup_min).resizable(false).frame(chrome_frame).show(ui, |ui| {
                let words = &Env::of(ui);
                heading(ui, text(words, "Settings"), 2);
                ui.add_space(space.gap.item);
                let previous_page = self.settings;
                let buttons = SETTINGS.map(|page| {
                    let button = egui::Button::selectable(previous_page == page, text(words, page));
                    let response = ui.add_sized([ui.available_width(), size.button], button);
                    if response.clicked() {
                        self.settings = page;
                    }
                    response.id
                });
                if self.settings != previous_page {
                    for (page, id) in SETTINGS.into_iter().zip(buttons) {
                        ctx.accesskit_node_builder(id, |node| {
                            node.set_toggled(if self.settings == page { egui::accesskit::Toggled::True } else { egui::accesskit::Toggled::False });
                        });
                    }
                    ctx.request_repaint();
                }
            });
        }
        egui::CentralPanel::default().show(ui, |ui| {
            let session_tab = matches!(self.screen, Screen::Terminal | Screen::Agent).then(|| self.session_tabs(ui));
            let mut body = |ui: &mut Ui| match self.screen {
                Screen::Terminal => self.terminal(ui),
                screen => {
                    let scrollbar = match screen {
                        Screen::Accounts => "Accounts and usage",
                        Screen::Settings => self.settings,
                        _ => screen.label(),
                    };
                    let scroll = ScrollArea::vertical();
                    let scroll = match screen {
                        Screen::Settings => scroll.id_salt((screen.label(), self.settings)),
                        _ => scroll.id_salt(screen.label()),
                    };
                    scroll
                        .vertical_scroll_bar_label(text(&Env::of(ui), scrollbar))
                        .show(ui, |ui| match screen {
                            Screen::Accounts => self.accounts(ui),
                            Screen::Hosts => {
                                if std::mem::take(&mut self.reveal_selected_host) {
                                    ui.scroll_to_cursor(Some(egui::Align::Min));
                                }
                                self.hosts(ui);
                            }
                            Screen::Agent => self.agent(ui),
                            Screen::Settings => self.settings(ui),
                            Screen::Terminal | Screen::Palette | Screen::Tools => {}
                        })
                        .inner
                }
            };
            if let Some(active_tab) = session_tab {
                ui.scope_builder(egui::UiBuilder::new().id_salt("session-panel").accessibility_role(egui::accesskit::Role::TabPanel), |ui| {
                    let panel = ui.unique_id();
                    ui.ctx().accesskit_node_builder(panel, |node| node.set_labelled_by(vec![active_tab.accesskit_id()]));
                    ui.ctx().accesskit_node_builder(active_tab, |node| node.set_controls(vec![panel.accesskit_id()]));
                    body(ui);
                });
            } else {
                body(ui);
            }
        });

        // This group is the workspace behind the command palette, including its navigation and status.
        ctx.accesskit_node_builder(ui.unique_id(), |node| node.set_role(egui::accesskit::Role::Group));
        if self.palette {
            self.command_palette(&ctx);
            if self.palette {
                hide_from_accessibility(&ctx, ui.unique_id());
            }
        }
        if self.sample_notice && self.screen == Screen::Terminal && !self.palette && !self.show_tools_in_capture {
            let inset = space.inset.screen;
            let offset = [-inset, -(inset + 2.0 * size.control.md)];
            let notice = egui::Area::new(egui::Id::unique("sample-usage-notice")).anchor(egui::Align2::RIGHT_BOTTOM, offset);
            notice.show(&ctx, |ui| {
                ui.set_max_width(size.float.width);
                let words = &Env::of(ui);
                card(ui, text(words, "Codex 2 is usable again"), |ui| {
                    ui.weak(text(words, "Sample notification · 14:20"));
                    ui.label(text(words, "5-hour usage reset early. Weekly quota has 82% left."));
                    ui.horizontal_wrapped(|ui| {
                        if action(ui, words, "Account details", true) {
                            self.open_screen(Screen::Accounts);
                        }
                        let dismiss = ui.button(text(words, "Dismiss"));
                        if notifications_activated(&dismiss) {
                            self.sample_notice = false;
                            if dismiss.has_focus()
                                && let Some(opener) = self.notifications_opener
                            {
                                ctx.memory_mut(|memory| memory.request_focus(opener));
                            }
                            ctx.request_repaint();
                        }
                    });
                });
            });
        }
        if self.notifications {
            self.show_notifications(&ctx, workspace_shortcuts);
        }
        if !self.palette && (self.focus_screen || self.palette_return_focus.is_some()) {
            ctx.request_repaint();
        }
        if self.capture.is_some() && self.capture_frames < 3 {
            ctx.request_repaint();
            self.capture_frames += 1;
        } else if let Some(send) = self.capture.take() {
            let close = ctx.clone();
            ctx.request_screenshot(move |image| {
                let _ = send.try_send(image);
                close.send_viewport_cmd(egui::ViewportCommand::Close);
            });
        }
    }
}

#[cfg(test)]
mod palette_focus_tests {
    use super::*;

    #[test]
    fn closing_the_palette_after_a_quick_reopen_restores_opener_focus() {
        let ctx = egui::Context::default();
        let spec = craft::ui::InstallSpec::new(craft::host::target::ShellInfo::current(), Arc::new(craft::window::system::SystemWindows));
        craft::ui::install(&ctx, spec).unwrap();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let logo = ctx.load_texture("logo", egui::ColorImage::example(), egui::TextureOptions::LINEAR);
        let theme = Arc::new(craft::theme::format::parse(include_bytes!("shellcraft-theme.json")).unwrap().theme);
        let sizes = Arc::new(AppSizes::parse(b"{}").unwrap());
        let mut preview = Preview::new(Screen::Terminal, None, logo, theme, sizes);
        let opener = egui::Id::unique("palette-test-opener");
        let frame = |preview: &mut Preview, events| {
            let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1440.0, 900.0));
            let mut input = egui::RawInput { screen_rect: Some(screen_rect), events, ..Default::default() };
            eframe::App::raw_input_hook(preview, &ctx, &mut input);
            let mut output = ctx.run_ui(input, |ui| {
                let opener_rect = egui::Rect::from_min_size(ui.min_rect().min, vec2(1.0, 1.0));
                ui.interact(opener_rect, opener, egui::Sense::focusable_noninteractive());
                eframe::App::ui(preview, ui, &mut eframe::Frame::_new_kittest());
            });
            output.textures_delta.clear();
        };
        let escape = || {
            let key = |pressed| egui::Event::Key { key: Key::Escape, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
            vec![key(true), key(false)]
        };

        frame(&mut preview, Vec::new());
        preview.open_palette(&ctx, Some(opener));
        frame(&mut preview, Vec::new());
        frame(&mut preview, escape());
        assert!(!preview.palette);

        // Reopen before the pass that would return focus to the opener.
        preview.open_palette_from_shortcut(&ctx);
        frame(&mut preview, Vec::new());
        assert!(preview.palette);
        frame(&mut preview, escape());
        assert!(!preview.palette);
        frame(&mut preview, Vec::new());
        frame(&mut preview, Vec::new());

        assert_eq!(ctx.memory(|memory| memory.focused()), Some(opener));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::accesskit::{Node, NodeId, Role};

    /// The nodes of the accessibility tree after `show` draws a preview without a window, in the pseudo locale: text
    /// that went through translation reads as `⟦text⟧`.
    fn accessibility_nodes(show: impl Fn(&mut Preview, &mut Ui)) -> Vec<(egui::accesskit::NodeId, egui::accesskit::Node)> {
        use craft::i18n::{I18n, Lang};
        let ctx = egui::Context::default();
        let spec = craft::ui::InstallSpec::new(craft::host::target::ShellInfo::current(), Arc::new(craft::window::system::SystemWindows));
        craft::ui::install(&ctx, spec).unwrap();
        let (i18n, _) = I18n::from_owned([], &[]);
        let app = craft::host::AppInfo { id: "shellcraft", name: "ShellCraft", version: "0" };
        let host = Arc::new(craft::host::Host::builder(app).i18n(Arc::new(i18n)).lang(Lang::PSEUDO).build());
        ctx.enable_accesskit();
        let logo = ctx.load_texture("logo", egui::ColorImage::example(), egui::TextureOptions::LINEAR);
        let theme = Arc::new(craft::theme::format::parse(include_bytes!("shellcraft-theme.json")).unwrap().theme);
        let mut preview = Preview::new(Screen::Terminal, None, logo, theme, Arc::new(AppSizes::parse(b"{}").unwrap()));
        let mut output = egui::FullOutput::default();
        // A dialog's first frame only measures it.
        for _ in 0..2 {
            let mut input = egui::RawInput::default();
            eframe::App::raw_input_hook(&mut preview, &ctx, &mut input);
            frame::set_input(&ctx, FrameInput::new(preview.root.clone()).host(Arc::clone(&host)));
            output = ctx.run_ui(input, |ui| show(&mut preview, ui));
            output.textures_delta.clear();
        }
        output.platform_output.accesskit_update.unwrap().nodes
    }

    #[test]
    fn a_field_or_menu_is_named_by_its_visible_text_when_it_holds_a_value() {
        use egui::accesskit::Role;
        // A hint alone is not a name: assistive technology no longer gets it once the field has text.
        let vault = accessibility_nodes(|preview, ui| {
            preview.vault_filter = "key".into();
            preview.vault(ui);
        });
        let palette = accessibility_nodes(|preview, ui| {
            preview.filter = "run".into();
            preview.command_palette(ui.ctx());
        });
        let accounts = accessibility_nodes(|preview, ui| preview.accounts(ui));
        let agent = accessibility_nodes(|preview, ui| preview.agent(ui));
        let mut unnamed = Vec::new();
        for (screen, nodes, role) in [
            ("vault", vault, Role::TextInput),
            ("palette", palette, Role::TextInput),
            ("accounts", accounts, Role::ComboBox),
            ("agent", agent, Role::MultilineTextInput),
        ] {
            let controls: Vec<_> = nodes.iter().map(|(_, node)| node).filter(|node| node.role() == role).collect();
            assert!(!controls.is_empty(), "{screen}");
            for control in controls {
                let label = control.labelled_by().first().and_then(|id| nodes.iter().find(|(other, _)| other == id));
                let name = control.label().or(label.and_then(|(_, label)| label.value()));
                // The visible text of a field is its hint, and that of a rotation menu is the label before it.
                if name != control.placeholder().or(Some("⟦Rotation⟧")) || !name.is_some_and(|name| name.starts_with('⟦')) {
                    unnamed.push((screen, name.map(str::to_owned)));
                }
            }
        }
        assert!(unnamed.is_empty(), "{unnamed:?}");
    }

    #[test]
    fn resource_amounts_are_translated() {
        let nodes = accessibility_nodes(|preview, ui| preview.hosts(ui));
        // A meter shows "used / total", the load without a unit, and a job shows its share of the CPU.
        for form in [" / ", "% CPU"] {
            let amounts: Vec<_> = nodes.iter().filter_map(|(_, node)| node.value()).filter(|text| text.contains(form)).collect();
            assert!(!amounts.is_empty(), "{form}");
            assert!(amounts.iter().all(|text| text.starts_with('⟦')), "{amounts:?}");
        }
    }

    /// The egui text sizes, spacing and layout sizes the preview applies under the size overrides `sizes`.
    fn applied(sizes: &str) -> Vec<f32> {
        let ctx = egui::Context::default();
        let logo = ctx.load_texture("logo", egui::ColorImage::example(), egui::TextureOptions::LINEAR);
        let theme = Arc::new(craft::theme::format::parse(include_bytes!("shellcraft-theme.json")).unwrap().theme);
        let sizes = Arc::new(AppSizes::parse(sizes.as_bytes()).unwrap());
        let mut preview = Preview::new(Screen::Terminal, None, logo, theme, sizes);
        eframe::App::raw_input_hook(&mut preview, &ctx, &mut egui::RawInput::default());
        let style = ctx.style_of(egui::Theme::Dark);
        let mut values: Vec<f32> = style.text_styles.values().map(|font| font.size).collect();
        values.extend([style.spacing.item_spacing.x, style.spacing.item_spacing.y, style.spacing.interact_size.y]);
        values.push(Metrics::of(&ctx).space.pad.regular);
        values
    }

    /// The preview running without a window.
    struct Stage {
        ctx: egui::Context,
        preview: Preview,
    }

    impl Stage {
        fn new(screen: Screen) -> Self {
            let ctx = egui::Context::default();
            let spec = craft::ui::InstallSpec::new(craft::host::target::ShellInfo::current(), Arc::new(craft::window::system::NoWindows));
            craft::ui::install(&ctx, spec).unwrap();
            ctx.enable_accesskit();
            // A dialog fades in, which dims its colors.
            ctx.all_styles_mut(|style| style.animation_time = 0.0);
            let logo = ctx.load_texture("logo", egui::ColorImage::example(), egui::TextureOptions::LINEAR);
            let theme = Arc::new(craft::theme::format::parse(include_bytes!("shellcraft-theme.json")).unwrap().theme);
            let sizes = Arc::new(AppSizes::parse(include_bytes!("shellcraft-sizes.json")).unwrap());
            Self { ctx, preview: Preview::new(screen, None, logo, theme, sizes) }
        }

        /// One frame in a window `width` wide and tall enough that no screen scrolls.
        fn frame(&mut self, width: f32) -> Picture {
            self.frame_with_events(width, Vec::new())
        }

        fn frame_with_events(&mut self, width: f32, events: Vec<egui::Event>) -> Picture {
            let window = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 4000.0));
            let mut input = egui::RawInput { screen_rect: Some(window), events, ..Default::default() };
            eframe::App::raw_input_hook(&mut self.preview, &self.ctx, &mut input);
            let mut output = self.ctx.run_ui(input, |ui| eframe::App::ui(&mut self.preview, ui, &mut eframe::Frame::_new_kittest()));
            output.textures_delta.clear();
            Picture {
                boxes: output
                    .shapes
                    .into_iter()
                    .filter_map(|clipped| if let egui::Shape::Rect(shape) = clipped.shape { Some(shape) } else { None })
                    .collect(),
                tree: output.platform_output.accesskit_update.unwrap(),
                visuals: self.ctx.global_style().visuals.clone(),
            }
        }

        /// The last of a few frames, for a layout that has settled.
        fn settled(&mut self, width: f32) -> Picture {
            for _ in 0..3 {
                let _ = self.frame(width);
            }
            self.frame(width)
        }
    }

    /// The rectangles a frame painted, its accessibility tree and the visuals it was drawn in.
    struct Picture {
        boxes: Vec<egui::epaint::RectShape>,
        tree: egui::accesskit::TreeUpdate,
        visuals: egui::Visuals,
    }

    impl Picture {
        fn node(&self, id: egui::accesskit::NodeId) -> &egui::accesskit::Node {
            &self.tree.nodes.iter().find(|(other, _)| *other == id).unwrap().1
        }

        /// The nodes from `id` down that a screen reader can come to: it skips a hidden node with everything under it.
        fn read_from(&self, id: egui::accesskit::NodeId) -> Vec<egui::accesskit::NodeId> {
            let mut found = Vec::new();
            let mut next = vec![id];
            while let Some(id) = next.pop() {
                if !self.node(id).is_hidden() {
                    found.push(id);
                    next.extend(self.node(id).children());
                }
            }
            found
        }

        fn read(&self) -> Vec<egui::accesskit::NodeId> {
            self.read_from(self.tree.tree.as_ref().unwrap().root)
        }

        /// Whether a screen reader can come to the text `text`, as a label or as the name of a control.
        fn reads(&self, text: &str) -> bool {
            self.read().into_iter().any(|id| [self.node(id).label(), self.node(id).value()].contains(&Some(text)))
        }

        /// The outlines of the cards and terminal panes.
        fn cards(&self) -> Vec<egui::Rect> {
            let fills = [self.visuals.window_fill, self.visuals.code_bg_color];
            let card = |shape: &&egui::epaint::RectShape| fills.contains(&shape.fill) && shape.stroke.width > 0.0;
            self.boxes.iter().filter(card).map(|shape| shape.rect).collect()
        }
    }

    /// Every screen with cards or panes side by side, by the name a failure is reported under.
    fn column_screens() -> Vec<(String, Stage)> {
        let screens = [Screen::Terminal, Screen::Accounts, Screen::Hosts, Screen::Agent];
        let mut screens: Vec<_> = screens.map(|screen| (screen.label().to_owned(), Stage::new(screen))).into();
        // The notice of the terminal screen floats over its panes.
        screens[0].1.preview.sample_notice = false;
        for page in ["Vault", "Accounts", "Hosts"] {
            let mut stage = Stage::new(Screen::Settings);
            stage.preview.settings = page;
            screens.push((format!("Settings, {page}"), stage));
        }
        screens
    }

    #[test]
    fn vault_item_categories_have_one_tab_stop_and_wrap_arrow_selection() {
        use craft::i18n::{Digits, Format, Region};
        use egui::accesskit::{Action, ActionRequest, Toggled, TreeId};

        let width = 900.0;
        let mut stage = Stage::new(Screen::Settings);
        stage.preview.settings = "Vault";
        let find = |picture: &Picture, label: &str| picture.read().into_iter().find(|id| picture.node(*id).label() == Some(label)).unwrap();
        let tap =
            |key, modifiers| [true, false].map(|pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }).to_vec();
        let action =
            |action, target_node| egui::Event::AccessKitActionRequest(ActionRequest { action, target_tree: TreeId::ROOT, target_node, data: None });
        let picture = stage.settled(width);
        let filter = find(&picture, "Filter items");
        let all = find(&picture, "All");
        let ssh_hosts = find(&picture, "SSH hosts");
        let keys = find(&picture, "API keys");
        let _ = stage.frame_with_events(width, vec![action(Action::Focus, filter)]);
        assert_eq!(stage.settled(width).tree.focus, filter);
        let text_arrow = stage.frame_with_events(width, tap(Key::ArrowLeft, egui::Modifiers::NONE));
        assert_eq!(text_arrow.tree.focus, filter);
        assert_eq!(text_arrow.node(all).toggled(), Some(Toggled::True));

        let entered = stage.frame_with_events(width, tap(Key::Tab, egui::Modifiers::NONE));
        assert_eq!(entered.tree.focus, all);
        let wrapped = stage.frame_with_events(width, tap(Key::ArrowLeft, egui::Modifiers::NONE));
        assert_eq!(wrapped.tree.focus, keys);
        assert_eq!(wrapped.node(keys).toggled(), Some(Toggled::True));
        assert_eq!(wrapped.node(all).toggled(), Some(Toggled::False));
        assert!(wrapped.reads("Anthropic API"));
        assert!(!wrapped.reads("github-deploy"));
        let count = Format::new(&Region::system(), Digits::Locale).integer(3);
        let status = wrapped.node(find(&wrapped, &format!("API keys. {count} matching items")));
        assert_eq!(status.role(), Role::Status);
        assert_eq!(status.live(), Some(egui::accesskit::Live::Polite));

        let mut tab_and_arrow = tap(Key::Tab, egui::Modifiers::SHIFT);
        tab_and_arrow.extend(tap(Key::ArrowDown, egui::Modifiers::NONE));
        let _ = stage.frame_with_events(width, tab_and_arrow);
        assert_eq!(stage.settled(width).tree.focus, filter);
        let reentered = stage.frame_with_events(width, tap(Key::Tab, egui::Modifiers::NONE));
        assert_eq!(reentered.tree.focus, keys);

        let newer_focus = stage.frame_with_events(width, vec![action(Action::Focus, all), action(Action::Focus, filter)]);
        assert_eq!(newer_focus.tree.focus, filter);
        let at_focused = stage.frame_with_events(width, vec![action(Action::Focus, all)]);
        assert_eq!(at_focused.tree.focus, all);
        assert_eq!(at_focused.node(keys).toggled(), Some(Toggled::True));
        let _ = stage.frame_with_events(width, tap(Key::Tab, egui::Modifiers::SHIFT));
        assert_eq!(stage.settled(width).tree.focus, filter);
        let reentered = stage.frame_with_events(width, tap(Key::Tab, egui::Modifiers::NONE));
        assert_eq!(reentered.tree.focus, keys);

        let activated = stage.frame_with_events(width, vec![action(Action::Click, all)]);
        assert_eq!(activated.tree.focus, all);
        assert_eq!(activated.node(all).toggled(), Some(Toggled::True));

        let mut arrow_and_enter = tap(Key::ArrowRight, egui::Modifiers::NONE);
        arrow_and_enter.extend(tap(Key::Enter, egui::Modifiers::NONE));
        let moved = stage.frame_with_events(width, arrow_and_enter);
        assert_eq!(moved.tree.focus, ssh_hosts);
        assert_eq!(moved.node(ssh_hosts).toggled(), Some(Toggled::True));
        assert_eq!(moved.node(all).toggled(), Some(Toggled::False));
    }

    #[test]
    fn cards_never_overlap_or_leave_the_window() {
        for (name, mut stage) in column_screens() {
            let _ = stage.settled(1440.0);
            // The first frame after each change of width counts: the window is resized by dragging its edge.
            for width in [1440.0, 1100.0, 1000.0, 900.0, 1200.0, 1440.0] {
                let cards = stage.frame(width).cards();
                assert!(cards.len() > 1, "{name} at {width}");
                for (index, card) in cards.iter().enumerate() {
                    assert!(card.right() <= width, "{name} at {width}: {card:?}");
                    for other in &cards[index + 1..] {
                        assert!(!card.shrink(1.0).intersects(*other), "{name} at {width}: {card:?} {other:?}");
                    }
                }
            }
            let cards = stage.frame(1440.0).cards();
            let beside = |a: &egui::Rect| cards.iter().any(|b| a.right() <= b.left() && a.y_range().contains(b.center().y));
            assert!(cards.iter().any(beside), "{name}: no cards side by side in a wide window");
        }
    }

    #[test]
    fn header_menus_restore_focus_when_cancelled_or_selecting_the_current_project() {
        let mut stage = Stage::new(Screen::Terminal);
        let width = 900.0;
        let event = |key, pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        let tap = |key| vec![event(key, true), event(key, false)];

        let _ = stage.settled(width);
        let project_focused = stage.frame_with_events(width, tap(Key::Tab));
        assert_eq!(project_focused.node(project_focused.tree.focus).label(), Some(PROJECT));
        let project = stage.ctx.memory(|memory| memory.focused()).unwrap();
        let tools = stage.preview.tools_id.unwrap();

        for (opener, entry, next) in [(project, PROJECT, "Tools"), (tools, "Terminal", "Search commands, sessions, hosts")] {
            stage.ctx.memory_mut(|memory| memory.request_focus(opener));
            let _ = stage.frame_with_events(width, tap(Key::Enter));
            let _ = stage.settled(width);
            let _ = stage.frame_with_events(width, tap(Key::ArrowDown));
            let menu = stage.settled(width);
            assert_ne!(menu.tree.focus, opener.accesskit_id());
            assert_eq!(menu.node(menu.tree.focus).label(), Some(entry));

            let _ = stage.frame_with_events(width, vec![event(Key::Escape, true)]);
            let _ = stage.frame_with_events(width, vec![event(Key::Escape, true), event(Key::Escape, false)]);
            assert_eq!(stage.settled(width).tree.focus, opener.accesskit_id());
            let after_tab = stage.frame_with_events(width, tap(Key::Tab));
            assert_eq!(after_tab.node(after_tab.tree.focus).label(), Some(next));
        }

        for reopen in [false, true] {
            stage.ctx.memory_mut(|memory| memory.request_focus(project));
            let _ = stage.frame_with_events(width, tap(Key::Enter));
            let _ = stage.settled(width);
            let _ = stage.frame_with_events(width, tap(Key::ArrowDown));
            let menu = stage.settled(width);
            assert_ne!(menu.tree.focus, project.accesskit_id());
            assert_eq!(menu.node(menu.tree.focus).label(), Some(PROJECT));
            let _ = stage.frame_with_events(width, vec![event(Key::Enter, true)]);

            let mut release = vec![event(Key::Enter, true), event(Key::Enter, false)];
            if reopen {
                release.extend(tap(Key::Enter));
            }
            let _ = stage.frame_with_events(width, release);
            let project_button = stage.ctx.read_response(project).unwrap();
            assert_eq!(egui::Popup::is_id_open(&stage.ctx, egui::Popup::default_response_id(&project_button)), reopen);
            assert_eq!(stage.settled(width).tree.focus, project.accesskit_id());
        }
    }

    #[test]
    fn releasing_escape_keeps_focus_inside_a_project_menu_reopened_by_pointer() {
        let mut stage = Stage::new(Screen::Terminal);
        let width = 900.0;
        let event = |key, pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        let tap = |key| vec![event(key, true), event(key, false)];

        let _ = stage.settled(width);
        let _ = stage.frame_with_events(width, tap(Key::Tab));
        let opener = stage.ctx.memory(|memory| memory.focused()).unwrap();
        let button = stage.ctx.read_response(opener).unwrap();
        let popup_id = egui::Popup::default_response_id(&button);
        let _ = stage.frame_with_events(width, tap(Key::Enter));
        let _ = stage.settled(width);
        assert!(egui::Popup::is_id_open(&stage.ctx, popup_id));
        let _ = stage.frame_with_events(width, tap(Key::ArrowDown));
        let _ = stage.frame_with_events(width, vec![event(Key::Escape, true)]);
        assert!(!egui::Popup::is_id_open(&stage.ctx, popup_id));

        let _ = stage.frame_with_events(width, tap(Key::Tab));
        let pos = stage.ctx.read_response(opener).unwrap().rect.center();
        let click = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let _ = stage.frame_with_events(width, vec![egui::Event::PointerMoved(pos), click(true)]);
        let _ = stage.frame_with_events(width, vec![click(false)]);
        let _ = stage.settled(width);
        assert!(egui::Popup::is_id_open(&stage.ctx, popup_id));
        let _ = stage.frame_with_events(width, tap(Key::ArrowDown));
        let menu = stage.settled(width);
        let entry = stage.ctx.memory(|memory| memory.focused()).unwrap();
        assert_eq!(stage.ctx.read_response(entry).unwrap().layer_id.id, popup_id);
        assert_eq!(menu.node(entry.accesskit_id()).label(), Some(PROJECT));

        let released = stage.frame_with_events(width, vec![event(Key::Escape, false)]);
        assert_eq!(released.tree.focus, entry.accesskit_id());
    }

    #[test]
    fn session_tab_focus_stays_with_the_tab_across_agent_and_terminal() {
        let width = 900.0;
        let assert_panel = |picture: &Picture, tab_id| {
            let visible = picture.read();
            let panels: Vec<_> = visible.iter().copied().filter(|id| picture.node(*id).role() == Role::TabPanel).collect();
            let selected_tabs: Vec<_> =
                visible.iter().copied().filter(|id| picture.node(*id).role() == Role::Tab && picture.node(*id).is_selected() == Some(true)).collect();
            assert_eq!(selected_tabs, [tab_id]);
            assert_eq!(picture.node(tab_id).controls(), panels);
            assert_eq!(panels.len(), 1);
            assert_eq!(picture.node(panels[0]).labelled_by(), [tab_id]);
            panels[0]
        };
        let tap = |key| {
            [true, false]
                .map(|pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE })
                .to_vec()
        };
        let mut stage = Stage::new(Screen::Terminal);
        let mut picture = stage.settled(width);
        for _ in 0..40 {
            if picture.node(picture.tree.focus).label() == Some("Agent session") {
                break;
            }
            picture = stage.frame_with_events(width, tap(Key::Tab));
        }
        let agent_tab = picture.tree.focus;
        assert_eq!(picture.node(agent_tab).label(), Some("Agent session"));
        let tab_list = picture.read().into_iter().map(|id| picture.node(id)).find(|node| node.label() == Some("Session tabs")).unwrap();
        assert_eq!(tab_list.role(), egui::accesskit::Role::TabList);
        assert_eq!(tab_list.children().len(), TABS.len());
        assert!(tab_list.children().contains(&agent_tab));
        assert_eq!(picture.node(agent_tab).role(), egui::accesskit::Role::Tab);
        assert_eq!(picture.node(agent_tab).is_selected(), Some(false));
        assert!(picture.node(agent_tab).controls().is_empty());
        let initial_tab = tab_list.children()[0];
        assert_panel(&picture, initial_tab);

        let agent = stage.frame_with_events(width, tap(Key::Enter));
        assert!(agent.reads("Conversation"));
        assert_eq!(agent.tree.focus, agent_tab);
        let panel = assert_panel(&agent, agent_tab);
        assert!(agent.read_from(panel).into_iter().any(|id| agent.node(id).label() == Some("Conversation")));
        assert!(agent.node(initial_tab).controls().is_empty());
        let next = stage.frame_with_events(width, tap(Key::Tab));
        let terminal_tab = next.tree.focus;
        assert_eq!(next.node(terminal_tab).label(), Some("craft-libs"));

        let terminal = stage.frame_with_events(width, tap(Key::Enter));
        assert!(stage.preview.screen == Screen::Terminal && stage.preview.tab == 3);
        assert_eq!(terminal.tree.focus, terminal_tab);
        assert_eq!(terminal.node(agent_tab).is_selected(), Some(false));
        assert!(terminal.node(agent_tab).controls().is_empty());
        assert_panel(&terminal, terminal_tab);
    }

    #[test]
    fn settings_navigation_announces_the_page_it_displays() {
        let width = 900.0;
        let mut stage = Stage::new(Screen::Settings);
        stage.preview.settings = "Appearance";
        let mut picture = stage.settled(width);

        for page in ["Accounts", "Appearance"] {
            let button = picture
                .read()
                .into_iter()
                .find(|id| {
                    let node = picture.node(*id);
                    node.label() == Some(page) && node.toggled().is_some()
                })
                .unwrap();
            let focus = egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Focus,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: button,
                data: None,
            });
            let focused = stage.frame_with_events(width, vec![focus]);
            assert_eq!(focused.tree.focus, button);

            let enter = |pressed| egui::Event::Key { key: Key::Enter, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
            picture = stage.frame_with_events(width, vec![enter(true), enter(false)]);
            let pressed: Vec<_> = picture
                .read()
                .into_iter()
                .map(|id| picture.node(id))
                .filter(|node| node.toggled() == Some(egui::accesskit::Toggled::True))
                .filter_map(egui::accesskit::Node::label)
                .filter(|label| SETTINGS.contains(label))
                .collect();
            let title = if page == "Accounts" { "Accounts and usage" } else { page };
            assert!(picture.read().into_iter().map(|id| picture.node(id)).any(|node| node.role() == Role::Heading && node.label() == Some(title)));
            assert_eq!(picture.tree.focus, button);
            assert_eq!(pressed, [page], "Pressed Settings page when displaying {page}");
        }
    }

    #[test]
    fn settings_shortcut_respects_the_modal_and_uses_toolbar_focus() {
        let width = 900.0;
        let shortcut =
            |pressed| egui::Event::Key { key: Key::Comma, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::COMMAND };
        let activate = || vec![shortcut(true), shortcut(false)];
        let tap = |key| {
            [true, false]
                .map(|pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE })
                .to_vec()
        };
        let mut stage = Stage::new(Screen::Terminal);
        stage.preview.open_palette_from_shortcut(&stage.ctx);
        let _ = stage.settled(width);
        let _ = stage.frame_with_events(width, vec![shortcut(true)]);
        let modal = stage.settled(width);
        assert_eq!(modal.node(modal.tree.focus).label(), Some("Search commands"));
        assert_eq!(stage.preview.screen.label(), Screen::Terminal.label());

        let _ = stage.frame_with_events(width, tap(Key::Escape));
        let _ = stage.settled(width);
        let _ = stage.frame_with_events(width, vec![shortcut(true), shortcut(false)]);
        assert_eq!(stage.preview.screen.label(), Screen::Terminal.label());

        let _ = stage.frame_with_events(width, activate());
        let settings = stage.settled(width);
        assert_eq!(settings.node(settings.tree.focus).label(), Some("Settings"));
        let next = stage.frame_with_events(width, tap(Key::Tab));
        assert_eq!(next.node(next.tree.focus).label(), Some("General"));

        let _ = stage.frame_with_events(width, activate());
        let repeated = stage.settled(width);
        assert_eq!(repeated.node(repeated.tree.focus).label(), Some("General"));
    }

    #[test]
    fn direct_toolbar_navigation_keeps_focus_and_tab_order() {
        let width = 900.0;
        let tap = |key| {
            [true, false]
                .map(|pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE })
                .to_vec()
        };
        for (button, screen, next) in [
            ("Claude 2 · 62% left", Screen::Accounts, "Build host · Swap rising"),
            ("Build host · Swap rising", Screen::Hosts, "Notifications"),
            ("Settings", Screen::Settings, "General"),
        ] {
            let mut stage = Stage::new(Screen::Terminal);
            let mut picture = stage.settled(width);
            for _ in 0..7 {
                if picture.node(picture.tree.focus).label() == Some(button) {
                    break;
                }
                picture = stage.frame_with_events(width, tap(Key::Tab));
            }
            assert_eq!(picture.node(picture.tree.focus).label(), Some(button));
            let opener = picture.tree.focus;

            let _ = stage.frame_with_events(width, tap(Key::Enter));
            let opened = stage.settled(width);
            assert!(stage.preview.screen == screen, "{button} did not open the expected screen");
            assert_eq!(opened.tree.focus, opener, "{button} lost focus after navigation");
            let after_tab = stage.frame_with_events(width, tap(Key::Tab));
            assert_eq!(after_tab.node(after_tab.tree.focus).label(), Some(next));
        }
    }

    #[test]
    fn sidebar_session_switch_keeps_focus_and_tab_order() {
        let width = 900.0;
        let tap = |key| {
            [true, false]
                .map(|pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE })
                .to_vec()
        };
        for (start, session, destination, next) in [
            (Screen::Terminal, "Claude 2: fix issue 4412", Screen::Agent, "craft-libs"),
            (Screen::Agent, "vectorcraft-b: git", Screen::Terminal, "Claude 2: fix issue 4412"),
        ] {
            let mut stage = Stage::new(start);
            let mut picture = stage.settled(width);
            for _ in 0..15 {
                if picture.node(picture.tree.focus).label() == Some(session) {
                    break;
                }
                picture = stage.frame_with_events(width, tap(Key::Tab));
            }
            assert_eq!(picture.node(picture.tree.focus).label(), Some(session));
            let opener = picture.tree.focus;

            let _ = stage.frame_with_events(width, tap(Key::Enter));
            let opened = stage.settled(width);
            assert!(stage.preview.screen == destination, "{session} did not open the expected screen");
            assert_eq!(opened.tree.focus, opener, "{session} lost focus after switching sessions");
            let after_tab = stage.frame_with_events(width, tap(Key::Tab));
            assert_eq!(after_tab.node(after_tab.tree.focus).label(), Some(next));
        }
    }

    #[test]
    fn the_command_palette_is_the_only_thing_read_while_it_is_open() {
        let mut stage = Stage::new(Screen::Terminal);
        stage.preview.notifications = true;
        let closed = stage.settled(1440.0);
        assert!(closed.reads("Settings") && closed.reads("No live notifications in this preview."));

        let opener = stage.preview.tools_id.unwrap();
        let workspace = closed
            .read()
            .into_iter()
            .find(|id| closed.node(*id).role() == egui::accesskit::Role::Group && closed.read_from(*id).contains(&opener.accesskit_id()))
            .expect("the Tools button belongs to the workspace group");
        stage.ctx.memory_mut(|memory| memory.request_focus(opener));
        assert_eq!(stage.settled(1440.0).tree.focus, opener.accesskit_id());
        stage.preview.open_palette_from_shortcut(&stage.ctx);
        let open = stage.settled(1440.0);
        let palette = open.read().into_iter().find(|id| open.node(*id).role() == egui::accesskit::Role::Dialog).unwrap();
        assert_eq!(open.node(palette).label(), Some("Command palette"));
        assert!(open.node(palette).is_modal());
        assert!(open.node(workspace).is_hidden());
        let inside = open.read_from(palette);
        assert!(inside.contains(&open.tree.focus));
        for id in open.read() {
            let node = open.node(id);
            let text = node.label().or(node.value()).unwrap_or_default();
            assert!(text.is_empty() || inside.contains(&id), "{node:?}");
        }

        let escape = |pressed| egui::Event::Key { key: Key::Escape, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        let _ = stage.frame_with_events(1440.0, vec![escape(true), escape(false)]);
        let closed = stage.settled(1440.0);
        assert!(closed.reads("Settings"));
        assert!(closed.read().contains(&workspace));
        assert_eq!(closed.tree.focus, opener.accesskit_id());
    }

    #[test]
    fn palette_enter_keeps_query_focus_when_submission_is_unavailable() {
        for (query, repeat, modifiers) in [
            ("zz-no-preview-match", false, egui::Modifiers::NONE),
            ("run on build host", false, egui::Modifiers::NONE),
            ("open", false, egui::Modifiers::NONE),
            ("open settings", true, egui::Modifiers::NONE),
            ("open settings", false, egui::Modifiers::SHIFT),
            ("open settings", false, egui::Modifiers::ALT),
        ] {
            let mut stage = Stage::new(Screen::Terminal);
            stage.preview.open_palette_from_shortcut(&stage.ctx);
            stage.preview.filter = if repeat { "open" } else { query }.to_owned();
            let open = stage.settled(1440.0);
            assert_eq!(open.node(open.tree.focus).label(), Some("Search commands"));

            if repeat {
                // egui classifies a second press without a release as a repeat.
                let initial = egui::Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers };
                let _ = stage.frame_with_events(1440.0, vec![initial]);
                assert!(stage.preview.palette);
                stage.preview.filter = query.to_owned();
            }
            let enter = egui::Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat, modifiers };
            let after = stage.frame_with_events(1440.0, vec![enter]);
            assert!(stage.preview.palette, "Enter opened an unrelated command for {query:?} (repeat {repeat}, modifiers {modifiers:?})");
            assert!(stage.preview.screen == Screen::Terminal, "Enter changed screens for {query:?}");
            assert_eq!(after.node(after.tree.focus).label(), Some("Search commands"), "Enter moved the query focus for {query:?}");
        }
    }

    #[test]
    fn palette_submission_stays_with_the_focused_query_and_the_current_press() {
        let key = |key, pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        let enter = key(Key::Enter, true);
        let release = key(Key::Enter, false);
        let width = 1440.0;
        let mut stage = Stage::new(Screen::Terminal);
        stage.preview.filter = "open settings".to_owned();
        stage.preview.open_palette_from_shortcut(&stage.ctx);

        // The key that opened the palette is still in the input pass when search receives focus.
        let _ = stage.frame_with_events(width, vec![enter.clone()]);
        assert!(stage.preview.palette && stage.preview.screen == Screen::Terminal);
        let _ = stage.frame_with_events(width, vec![release.clone()]);

        stage.preview.filter = "open settingsx".to_owned();
        let frame = stage.frame_with_events(width, vec![key(Key::End, true), enter.clone(), key(Key::Backspace, true)]);
        assert_eq!(stage.preview.filter, "open settings");
        assert!(stage.preview.palette && stage.preview.screen == Screen::Terminal);
        assert_eq!(frame.node(frame.tree.focus).label(), Some("Search commands"));
        let _ = stage.frame_with_events(width, vec![release.clone()]);

        stage.preview.filter = "open setting".to_owned();
        let pos = stage.ctx.read_response(palette_search_id()).unwrap().rect.center();
        let paste = egui::Event::MiddleClickPaste { pos, text: "s".to_owned() };
        let frame = stage.frame_with_events(width, vec![egui::Event::PointerMoved(pos), enter.clone(), paste]);
        assert_eq!(stage.preview.filter, "open settings");
        assert!(stage.preview.palette && stage.preview.screen == Screen::Terminal);
        assert_eq!(frame.node(frame.tree.focus).label(), Some("Search commands"));
        let _ = stage.frame_with_events(width, vec![release.clone()]);

        let _ = stage.frame_with_events(width, vec![enter.clone()]);
        assert!(!stage.preview.palette && stage.preview.screen == Screen::Settings);
        let mut input = egui::RawInput { events: vec![enter.clone(), release.clone(), enter.clone()], ..Default::default() };
        eframe::App::raw_input_hook(&mut stage.preview, &stage.ctx, &mut input);
        assert_eq!(input.events, vec![release, enter]);
    }

    #[test]
    fn palette_enter_before_tab_does_not_activate_the_result() {
        let key = |key, pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        let width = 1440.0;
        let mut stage = Stage::new(Screen::Terminal);
        stage.preview.open_palette_from_shortcut(&stage.ctx);
        stage.preview.filter = "open settings".to_owned();
        let open = stage.settled(width);
        assert_eq!(open.node(open.tree.focus).label(), Some("Search commands"));

        let enter = key(Key::Enter, true);
        let after_tab = stage.frame_with_events(width, vec![enter.clone(), key(Key::Tab, true), key(Key::Tab, false)]);
        assert!(stage.preview.palette && stage.preview.screen == Screen::Terminal);
        assert_eq!(after_tab.node(after_tab.tree.focus).label(), Some("Open settings"));

        let repeat = egui::Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: true, modifiers: egui::Modifiers::NONE };
        let _ = stage.frame_with_events(width, vec![repeat]);
        assert!(stage.preview.palette && stage.preview.screen == Screen::Terminal);

        let _ = stage.frame_with_events(width, vec![key(Key::Enter, false), enter]);
        assert!(!stage.preview.palette && stage.preview.screen == Screen::Settings);
    }

    #[test]
    fn palette_shift_tab_before_enter_does_not_submit_the_query() {
        let key = |key, pressed, modifiers| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
        let width = 1440.0;
        let mut stage = Stage::new(Screen::Terminal);
        stage.preview.open_palette_from_shortcut(&stage.ctx);
        stage.preview.filter = "open settings".to_owned();
        let open = stage.settled(width);
        assert_eq!(open.node(open.tree.focus).label(), Some("Search commands"));

        let shift = egui::Modifiers::SHIFT;
        let _ = stage
            .frame_with_events(width, vec![key(Key::Tab, true, shift), key(Key::Tab, false, shift), key(Key::Enter, true, egui::Modifiers::NONE)]);
        assert!(stage.preview.palette && stage.preview.screen == Screen::Terminal);
        let after = stage.frame(width);
        assert_eq!(after.node(after.tree.focus).label(), Some("Close"));
    }

    #[test]
    fn palette_arrows_move_focus_without_running_another_result() {
        let width = 900.0;
        let tap = |key| {
            [true, false]
                .map(|pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE })
                .to_vec()
        };
        let mut stage = Stage::new(Screen::Terminal);
        stage.preview.filter = "open".to_owned();
        stage.preview.open_palette_from_shortcut(&stage.ctx);
        let open = stage.settled(width);
        assert_eq!(open.node(open.tree.focus).label(), Some("Search commands"));

        for (key, next) in
            [(Key::ArrowDown, "Open settings"), (Key::ArrowDown, "Open accounts"), (Key::ArrowUp, "Open settings"), (Key::ArrowUp, "Search commands")]
        {
            let _ = stage.frame_with_events(width, tap(key));
            let moved = stage.settled(width);
            assert_eq!(moved.node(moved.tree.focus).label(), Some(next));
        }

        let mut navigation = tap(Key::ArrowDown);
        navigation.extend(tap(Key::Enter));
        let _ = stage.frame_with_events(width, navigation);
        let moved = stage.settled(width);
        assert!(stage.preview.palette && stage.preview.screen == Screen::Terminal);
        assert_eq!(moved.node(moved.tree.focus).label(), Some("Open settings"));

        let _ = stage.frame_with_events(width, tap(Key::ArrowDown));
        let _ = stage.frame_with_events(width, tap(Key::Enter));
        assert!(!stage.preview.palette && stage.preview.screen == Screen::Accounts);
    }

    #[test]
    fn palette_agent_aliases_offer_one_actionable_result() {
        let width = 900.0;
        for query in ["agent session", "switch to agent session"] {
            let mut stage = Stage::new(Screen::Terminal);
            stage.preview.filter = query.to_owned();
            stage.preview.open_palette_from_shortcut(&stage.ctx);
            let palette = stage.settled(width);
            assert!(palette.reads("Switch to agent session"));
            assert!(!palette.reads("Agent session"));

            let enter = egui::Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
            let _ = stage.frame_with_events(width, vec![enter]);
            assert!(!stage.preview.palette);
            assert!(stage.preview.screen == Screen::Agent);
        }
    }

    #[test]
    fn palette_ambiguous_query_enter_repeats_do_not_activate_a_result() {
        let key = |key, pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        let width = 1440.0;
        let mut stage = Stage::new(Screen::Terminal);
        stage.preview.open_palette_from_shortcut(&stage.ctx);
        stage.preview.filter = "open".to_owned();
        let open = stage.settled(width);
        assert_eq!(open.node(open.tree.focus).label(), Some("Search commands"));

        let enter = key(Key::Enter, true);
        let rejected = stage.frame_with_events(width, vec![enter.clone()]);
        assert!(stage.preview.palette && stage.preview.screen == Screen::Terminal);
        assert_eq!(rejected.node(rejected.tree.focus).label(), Some("Search commands"));

        let after_tab = stage.frame_with_events(width, vec![key(Key::Tab, true), key(Key::Tab, false)]);
        assert_eq!(after_tab.node(after_tab.tree.focus).label(), Some("Open settings"));

        let repeat = egui::Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: true, modifiers: egui::Modifiers::NONE };
        let after_repeat = stage.frame_with_events(width, vec![repeat]);
        assert!(stage.preview.palette && stage.preview.screen == Screen::Terminal);
        assert_eq!(after_repeat.node(after_repeat.tree.focus).label(), Some("Open settings"));

        let _ = stage.frame_with_events(width, vec![key(Key::Enter, false), enter]);
        assert!(!stage.preview.palette && stage.preview.screen == Screen::Settings);
    }

    #[test]
    fn notifications_focus_close_and_return_to_the_opening_button() {
        let mut stage = Stage::new(Screen::Terminal);
        let width = 900.0;
        let _ = stage.settled(width);
        let opener = stage.preview.notifications_opener.unwrap();
        stage.ctx.memory_mut(|memory| memory.request_focus(opener));
        let enter = |pressed| egui::Event::Key { key: Key::Enter, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };

        let _ = stage.frame_with_events(width, vec![enter(true)]);
        let opened = stage.settled(width);
        assert!(stage.preview.notifications);
        assert_eq!(opened.node(opened.tree.focus).label(), Some("Close window"));
        let held_opening_key = stage.frame_with_events(width, vec![enter(true)]);
        assert!(stage.preview.notifications);
        assert_eq!(held_opening_key.node(held_opening_key.tree.focus).label(), Some("Close window"));
        let _ = stage.frame_with_events(width, vec![enter(false)]);
        for label in ["Hide", "Close window"] {
            let node = opened.tree.nodes.iter().find(|(_, node)| node.role() == Role::Button && node.label() == Some(label)).unwrap();
            let bounds = node.1.bounds().unwrap();
            assert!(bounds.width() >= 24.0 && bounds.height() >= 24.0, "{label} target is {bounds:?}");
        }

        let _ = stage.frame_with_events(width, vec![enter(true)]);
        let held_closing_key = stage.frame_with_events(width, vec![enter(true)]);
        assert!(!stage.preview.notifications);
        assert_eq!(held_closing_key.tree.focus, opener.accesskit_id());
        let _ = stage.frame_with_events(width, vec![enter(false)]);
    }

    #[test]
    fn dismissing_the_startup_notice_moves_focus_without_reusing_held_enter() {
        let mut stage = Stage::new(Screen::Terminal);
        let width = 900.0;
        let open = stage.settled(width);
        let opener = stage.preview.notifications_opener.unwrap().accesskit_id();
        let dismiss = open.read().into_iter().find(|id| open.node(*id).label() == Some("Dismiss")).unwrap();
        let focus = egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action: egui::accesskit::Action::Focus,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: dismiss,
            data: None,
        });
        let focused = stage.frame_with_events(width, vec![focus]);
        assert_eq!(focused.tree.focus, dismiss);

        let enter = |pressed| egui::Event::Key { key: Key::Enter, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        let _ = stage.frame_with_events(width, vec![enter(true)]);
        let held = stage.frame_with_events(width, vec![enter(true)]);
        assert!(!held.reads("Dismiss"));
        assert!(!stage.preview.notifications);
        assert_eq!(held.tree.focus, opener);

        let _ = stage.frame_with_events(width, vec![enter(false), enter(true)]);
        assert!(stage.preview.notifications);
    }

    #[test]
    fn progress_fills_stand_out_from_their_track_in_both_themes() {
        let contrast = |a: Color32, b: Color32| craft::theme::contrast_ratio(a.into(), b.into());
        for mode in [ModeChoice::Dark, ModeChoice::Light] {
            for screen in [Screen::Terminal, Screen::Accounts, Screen::Hosts, Screen::Agent] {
                let mut stage = Stage::new(screen);
                stage.preview.root.mode = mode;
                let picture = stage.settled(1440.0);
                let bars = picture.tree.nodes.iter().filter(|(_, node)| node.role() == egui::accesskit::Role::ProgressIndicator);
                let bounds: Vec<_> = bars.filter_map(|(_, node)| node.bounds()).collect();
                assert!(!bounds.is_empty(), "{}", screen.label());
                for bar in bounds {
                    let bar = egui::Rect::from_min_max(egui::pos2(bar.x0 as f32, bar.y0 as f32), egui::pos2(bar.x1 as f32, bar.y1 as f32));
                    let at_bar = |shape: &&egui::epaint::RectShape| {
                        shape.rect.min.distance(bar.min) < 1.0 && (shape.rect.height() - bar.height()).abs() < 1.0 && shape.fill.is_opaque()
                    };
                    let [track, fill] = picture.boxes.iter().filter(at_bar).map(|shape| shape.fill).collect::<Vec<_>>()[..] else {
                        panic!("{}: a bar is a track and a fill", screen.label())
                    };
                    let ratio = contrast(fill, track);
                    assert!(ratio >= 3.0, "{mode:?} {}: {fill:?} on {track:?} is {ratio}", screen.label());
                }
                // The same color is behind the text of a selected control.
                let selection = &picture.visuals.selection;
                assert!(contrast(selection.stroke.color, selection.bg_fill) >= 4.5, "{mode:?}");
            }
        }
    }

    #[test]
    fn text_and_spacing_follow_the_size_tokens() {
        let base = applied("{}");
        let larger = applied(
            r#"{"all": {
                "typography.caption.size": 14, "typography.body.size": 16, "typography.label.size": 16,
                "typography.heading.size": 20, "typography.mono.size": 16, "space.gap.inline": 30, "space.gap.row": 30,
                "size.control.md": 30, "space.pad.regular": 30
            }}"#,
        );
        assert!(base.iter().zip(&larger).all(|(base, larger)| larger > base), "{base:?} {larger:?}");
    }

    /// The nodes of the accessibility tree and the painted shapes of `screen` in the window's default size, once its
    /// layout has settled, with the visuals it was drawn in.
    struct Drawn {
        root: NodeId,
        nodes: Vec<(NodeId, Node)>,
        shapes: Vec<egui::Shape>,
        visuals: egui::Visuals,
        context: egui::Context,
    }

    impl Drawn {
        fn of(screen: Screen, mode: ModeChoice) -> Self {
            Self::at(screen, mode, vec2(1440.0, 900.0))
        }

        fn at(screen: Screen, mode: ModeChoice, window: egui::Vec2) -> Self {
            Self::draw(screen, mode, window, None)
        }

        fn draw(screen: Screen, mode: ModeChoice, window: egui::Vec2, filter: Option<&str>) -> Self {
            Self::settled(screen, mode, window, filter, false).0
        }

        fn settled(
            screen: Screen,
            mode: ModeChoice,
            window: egui::Vec2,
            filter: Option<&str>,
            animated: bool,
        ) -> (Self, impl FnMut(Vec<egui::Event>) -> Self) {
            const FRAME_DT: f32 = 1.0 / 60.0;
            let Stage { ctx, mut preview } = Stage::new(screen);
            if animated {
                let animation_time = egui::Style::default().animation_time;
                ctx.all_styles_mut(|style| style.animation_time = animation_time);
            }
            preview.root.mode = mode;
            if let Some(filter) = filter {
                preview.filter = filter.to_owned();
            }
            let window = egui::Rect::from_min_size(egui::Pos2::ZERO, window);
            let mut time = 0.0;
            let mut frame = move |events| {
                let mut input = egui::RawInput {
                    screen_rect: Some(window),
                    events,
                    time: animated.then_some(time),
                    predicted_dt: FRAME_DT,
                    ..Default::default()
                };
                time += f64::from(FRAME_DT);
                eframe::App::raw_input_hook(&mut preview, &ctx, &mut input);
                let mut output = ctx.run_ui(input, |ui| eframe::App::ui(&mut preview, ui, &mut eframe::Frame::_new_kittest()));
                output.textures_delta.clear();
                let tree = output.platform_output.accesskit_update.unwrap();
                Self {
                    root: tree.tree.unwrap().root,
                    nodes: tree.nodes,
                    shapes: output.shapes.into_iter().map(|clipped| clipped.shape).collect(),
                    visuals: ctx.global_style().visuals.clone(),
                    context: ctx.clone(),
                }
            };
            // Let the initial scrollbar animation finish with the pointer absent.
            let warmup_frames = if animated { 30 } else { 3 };
            for _ in 0..warmup_frames {
                frame(Vec::new());
            }
            (frame(Vec::new()), frame)
        }

        fn with_role(&self, role: Role) -> impl Iterator<Item = &Node> {
            self.nodes.iter().map(|(_, node)| node).filter(move |node| node.role() == role)
        }

        fn visible_order<'a>(&'a self, id: NodeId, ordered: &mut Vec<(NodeId, &'a Node)>) {
            let (_, node) = self.nodes.iter().find(|(key, _)| *key == id).unwrap();
            if !node.is_hidden() {
                ordered.push((id, node));
                for &child in node.children() {
                    self.visible_order(child, ordered);
                }
            }
        }

        /// What a screen reader calls `node`: its own name, else the text of the labels it points to.
        fn name(&self, node: &Node) -> String {
            let text = |id: &NodeId| self.nodes.iter().find(|(other, _)| other == id).and_then(|(_, label)| label.value()).unwrap_or_default();
            node.label().map_or_else(|| node.labelled_by().iter().map(text).collect(), str::to_owned)
        }

        fn pointer_target(&self, node_id: NodeId) -> Option<egui::Rect> {
            let bounds = self.nodes.iter().find(|(id, _)| *id == node_id)?.1.bounds()?;
            let nominal = egui::Rect::from_min_max(egui::pos2(bounds.x0 as f32, bounds.y0 as f32), egui::pos2(bounds.x1 as f32, bounds.y1 as f32));
            let visible = nominal.intersect(self.context.content_rect());
            if !visible.is_positive() {
                return None;
            }

            // Locate the original egui id through hit testing, then read its clipped pointer rectangle.
            let middle = visible.center();
            let inner = visible.shrink2(visible.size().min(vec2(1.0, 1.0)) / 4.0);
            [middle, inner.left_top(), inner.right_top(), inner.left_bottom(), inner.right_bottom()].into_iter().find_map(|point| {
                let (widgets, _, _) = self.context.widgets_at(egui::ViewportId::ROOT, point)?;
                let widget = widgets.into_iter().find(|id| id.accesskit_id() == node_id)?;
                let target = self.context.read_response(widget)?.interact_rect;
                target.is_positive().then_some(target)
            })
        }

        fn assert_pointer_target(&self, id: NodeId, node: &Node, target: egui::Rect) {
            let name = self.name(node);
            let role = node.role();
            assert!(target.width() >= MIN_CONTROL_TARGET && target.height() >= MIN_CONTROL_TARGET, "{role:?} control {name:?} measures {target:?}");
            let probe = egui::Rect::from_center_size(target.center(), egui::Vec2::splat(MIN_CONTROL_TARGET - 1.0));
            for point in [probe.center(), probe.left_top(), probe.right_top(), probe.left_bottom(), probe.right_bottom()] {
                let (_, click, drag) = self.context.widgets_at(egui::ViewportId::ROOT, point).unwrap();
                let winner = if role == Role::ScrollBar { drag } else { click };
                let winner = winner.map(|winner| winner.accesskit_id());
                assert_eq!(winner, Some(id), "{role:?} control {name:?} with target {target:?} did not receive input at {point:?}");
            }
        }

        fn assert_named_button_target(&self, name: &str) {
            let (id, node) = self
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Button && !node.is_disabled() && self.name(node) == name)
                .unwrap_or_else(|| panic!("Expected enabled button {name:?}"));
            let target = self.pointer_target(*id).unwrap_or_else(|| panic!("Expected visible pointer target for {name:?}"));
            self.assert_pointer_target(*id, node, target);
        }
    }

    #[test]
    fn preview_scrollbars_and_representative_buttons_have_usable_hit_targets() {
        let screens = [Screen::Terminal, Screen::Accounts, Screen::Hosts, Screen::Agent, Screen::Palette, Screen::Settings, Screen::Tools];
        let minimum_size = vec2(900.0, 600.0);
        for size in [vec2(1440.0, 900.0), minimum_size] {
            for screen in screens {
                let filter = (screen == Screen::Palette).then_some("Open settings");
                let drawn = Drawn::draw(screen, ModeChoice::Dark, size, filter);
                let mut visible = Vec::new();
                drawn.visible_order(drawn.root, &mut visible);
                let mut has_scrollbar = false;
                for (id, node) in visible {
                    assert_ne!(node.role(), Role::Splitter, "Fixed preview panels must not offer a resize target");
                    if node.role() == Role::ScrollBar
                        && !node.is_disabled()
                        && let Some(target) = drawn.pointer_target(id)
                    {
                        drawn.assert_pointer_target(id, node, target);
                        has_scrollbar = true;
                    }
                }
                if screen == Screen::Accounts || (screen == Screen::Settings && size == minimum_size) {
                    assert!(has_scrollbar, "Expected a scrollbar pointer target on {} at {size:?}", screen.label());
                }
                if screen == Screen::Palette {
                    drawn.assert_named_button_target("Open settings");
                }
            }
        }

        let (drawn, mut frame) = Drawn::settled(Screen::Terminal, ModeChoice::Dark, minimum_size, None, true);
        let sidebar_width = Metrics::of(&drawn.context).size.dock.column;
        let (id, node, target) = drawn
            .nodes
            .iter()
            .filter(|(_, node)| node.role() == Role::ScrollBar && !node.is_disabled())
            .filter_map(|(id, node)| Some((*id, node, drawn.pointer_target(*id)?)))
            .find(|(_, _, target)| target.left() > sidebar_width / 2.0 && target.right() <= sidebar_width && target.height() > target.width())
            .expect("Expected a vertical scrollbar in the project sidebar at minimum size");
        drawn.assert_pointer_target(id, node, target);
        let visible_claude_buttons = drawn
            .nodes
            .iter()
            .filter(|(id, node)| node.role() == Role::Button && drawn.name(node) == "Claude 1" && drawn.pointer_target(*id).is_some())
            .count();
        assert_eq!(visible_claude_buttons, 0, "Claude 1 should start below the sidebar viewport");

        // At minimum size the initial sidebar thumb covers the point 35% down the track.
        let track = node.bounds().unwrap();
        let press = egui::pos2(target.left() + 2.0, (track.y0 + 0.35 * (track.y1 - track.y0)) as f32);
        assert!(target.contains(press));
        let end = egui::pos2(press.x, target.bottom() - 2.0);
        let button =
            |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let add_project_top =
            |drawn: &Drawn| drawn.with_role(Role::Button).find(|node| drawn.name(node) == "Add project").unwrap().bounds().unwrap().y0;
        let initial_top = add_project_top(&drawn);

        frame(vec![egui::Event::PointerMoved(press), button(press, true)]);
        // The sidebar lays out its contents before the scrollbar processes pointer input.
        let held = frame(Vec::new());
        assert!((add_project_top(&held) - initial_top).abs() < 1.0, "Pressing the thumb should leave the sidebar in place");

        let dragging = frame(vec![egui::Event::PointerMoved(end)]);
        assert_eq!(dragging.context.dragged_id().map(|widget| widget.accesskit_id()), Some(id), "Expected the project scrollbar to receive the drag");
        frame(Vec::new());
        frame(vec![button(end, false)]);
        let scrolled = frame(Vec::new());
        scrolled.assert_named_button_target("Claude 1");
    }

    #[test]
    fn preview_scrollbars_identify_the_area_they_scroll() {
        let size = vec2(900.0, 600.0);
        for (screen, filter, expected) in [
            (Screen::Terminal, None, &["First terminal transcript", "Projects sidebar", "Second terminal transcript"][..]),
            (Screen::Settings, None, &["Vault"][..]),
            (Screen::Palette, Some(""), &["Command palette results"][..]),
        ] {
            let drawn = Drawn::draw(screen, ModeChoice::Dark, size, filter);
            let mut visible = Vec::new();
            drawn.visible_order(drawn.root, &mut visible);
            let mut labels: Vec<_> =
                visible.into_iter().filter(|(_, node)| node.role() == Role::ScrollBar).map(|(_, node)| drawn.name(node)).collect();
            labels.sort_unstable();
            assert_eq!(labels, expected, "Unexpected scrollbar names on {}", screen.label());
        }
    }

    #[test]
    fn terminal_minimum_window_places_transcript_before_build_status() {
        let drawn = Drawn::at(Screen::Terminal, ModeChoice::Dark, vec2(900.0, 600.0));
        let mut ordered = Vec::new();
        drawn.visible_order(drawn.root, &mut ordered);
        let ordered: Vec<_> = ordered.into_iter().map(|(_, node)| node).collect();
        let transcript = ordered.iter().position(|node| node.value() == Some("cargo-build ~/lanes/vc-4412 (fix/issue-4412)")).unwrap();
        let bars: Vec<_> = ordered.iter().enumerate().filter(|(_, node)| node.label() == Some("Build progress")).collect();
        assert_eq!(bars.len(), 1);
        let (progress, bar) = bars[0];
        assert!(transcript < progress);
        let transcript_bottom = ordered[transcript].bounds().unwrap().y1;
        let progress_top = bar.bounds().unwrap().y0;
        assert!(progress_top > transcript_bottom);
        let status_bounds = |name| ordered.iter().find(|node| node.value() == Some(name)).unwrap().bounds().unwrap();
        let coordination = status_bounds("Coordination: 2 urgent");
        let backends = status_bounds("Backends unavailable");
        assert!(coordination.y1 <= backends.y0 || coordination.x1 <= backends.x0);
    }

    #[test]
    fn every_progress_bar_has_the_expected_accessible_name() {
        let weekly = "Weekly limit · 59% left";
        for (screen, expected) in [
            (Screen::Terminal, &["0% left", "29% left", "62% left", "82% left", "91% left", "Build progress"][..]),
            (
                Screen::Accounts,
                &[
                    "5-hour limit · 0% left",
                    "5-hour limit · 29% left",
                    "5-hour limit · 62% left",
                    "5-hour limit · 82% left",
                    "5-hour limit · 91% left",
                    weekly,
                    weekly,
                    weekly,
                    weekly,
                    weekly,
                ],
            ),
            (Screen::Hosts, &["Disk", "Load", "Memory", "Swap"]),
            (Screen::Agent, &["0% left", "29% left", "62% left", "62% left", "82% left", "91% left", "Running on build host", "Weekly · 59% left"]),
        ] {
            let drawn = Drawn::of(screen, ModeChoice::Dark);
            let mut names: Vec<_> = drawn.with_role(Role::ProgressIndicator).map(|bar| drawn.name(bar)).collect();
            names.sort_unstable();
            assert_eq!(names, expected, "{}", screen.label());
        }
    }

    #[test]
    fn titles_are_headings_in_the_accessibility_tree() {
        for (screen, titles) in [
            (Screen::Terminal, &["Projects", "Hosts"][..]),
            (Screen::Accounts, &["Accounts and usage", "Upcoming resets"]),
            (Screen::Hosts, &["Hosts and lanes", "Machines"]),
            (Screen::Agent, &["Agent session", "Conversation"]),
            (Screen::Palette, &["Command palette"]),
            (Screen::Settings, &["Settings", "Vault sync"]),
        ] {
            let drawn = Drawn::of(screen, ModeChoice::Dark);
            for &title in titles {
                assert!(drawn.with_role(Role::Heading).any(|node| drawn.name(node) == title), "{}: {title}", screen.label());
            }
        }
    }

    #[test]
    fn control_and_focus_outlines_stand_out_in_both_themes() {
        let contrast = |a: Color32, b: Color32| craft::theme::contrast_ratio(a.into(), b.into());
        for mode in [ModeChoice::Dark, ModeChoice::Light] {
            let settings = Drawn::of(Screen::Settings, mode);
            let visuals = &settings.visuals;
            let widgets = &visuals.widgets;
            for surface in [visuals.panel_fill, visuals.faint_bg_color, visuals.window_fill] {
                for (state, widget) in [("hovered", &widgets.hovered), ("active", &widgets.active), ("open", &widgets.open)] {
                    let ratio = contrast(widget.bg_stroke.color, surface);
                    assert!(ratio >= 3.0, "{mode:?} {state} outline on {surface:?}: {ratio}");
                }
            }
            // The palette's field has the keyboard, and the vault's does not.
            let [focused, resting] = [("focused", Drawn::of(Screen::Palette, mode)), ("resting", settings)].map(|(state, drawn)| {
                let bounds = drawn.with_role(Role::TextInput).next().and_then(Node::bounds).unwrap();
                let corner = egui::pos2(bounds.x0 as f32, bounds.y0 as f32);
                let outline = drawn.shapes.iter().rev().find_map(|shape| match shape {
                    egui::Shape::Rect(rect) if rect.stroke.width > 0.0 && rect.rect.min.distance(corner) < 1.0 => Some(rect.stroke),
                    _ => None,
                });
                let outline = outline.unwrap_or(Stroke::new(0.0, drawn.visuals.window_fill));
                let ratio = contrast(outline.color, drawn.visuals.window_fill);
                assert!(ratio >= 3.0, "{mode:?} {state} field: {ratio}");
                outline.width
            });
            assert!(focused > resting, "{mode:?}: a focused field's outline is {focused} wide and a resting one's {resting}");
        }
    }
}
