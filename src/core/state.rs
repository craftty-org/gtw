use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime};

use chrono::{Datelike, Local, NaiveDate};
use ratatui::layout::Rect;

use crate::core::{
    Activity, ActivityCenter, ActivityKind, AppTheme, Article, Block, Bookmark, Cmd, Config, Feed,
    HistoryEntry, InlineKind, LibrarySnapshot, LinkKind, LinkTarget, LoadError, LoadStage, Loadable,
    MediaKind, MediaSpec, Msg, Priority, ReadingList, RequestId, SearchHit, SearchResults, Source,
    SurfaceId, TabId, ThemeEntry, VideoControl,
};
use crate::media::{AudioState, DecodedMedia, VideoState};
use crate::render::layout::{ArticleDoc, build_document};

const TOAST_TTL: Duration = Duration::from_secs(5);
/// Activities older than this are considered failed (spinners stop).
const ACTIVITY_TIMEOUT: Duration = Duration::from_secs(30);
/// Loadable surfaces stay spinning until this many seconds have elapsed.
const LOADING_TIMEOUT_SECS: u64 = 45;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Screen {
    Home,
    Article,
    Bookmarks,
    History,
    Lists,
    ListDetail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaneFocus {
    Nav,
    Content,
}

#[derive(Debug, Clone)]
pub struct Tab {
    pub id: TabId,
    pub title: String,
    pub article: Loadable<Article>,
    pub request: RequestId,
    pub scroll: u16,
    pub cursor_line: usize,
    pub pending_restore: Option<(u16, usize)>,
    pub visual_anchor: Option<usize>,
    pub doc: Option<ArticleDoc>,
    pub doc_width: u16,
    pub doc_media_enabled: bool,
    pub doc_max_media_height: u16,
    pub bookmarked: bool,
    pub pinned: bool,
    pub summary: String,
    pub media: Vec<MediaSpec>,
    pub heading_text: String,
    pub heading_prev: String,
    pub heading_anim_tick: u64,
    pub heading_anim_dir: i8,
}

impl Tab {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            id: TabId::new(),
            title: title.into(),
            article: Loadable::Idle,
            request: RequestId::new(),
            scroll: 0,
            cursor_line: 0,
            pending_restore: None,
            visual_anchor: None,
            doc: None,
            doc_width: 0,
            doc_media_enabled: true,
            doc_max_media_height: 18,
            bookmarked: false,
            pinned: false,
            summary: String::new(),
            media: Vec::new(),
            heading_text: String::new(),
            heading_prev: String::new(),
            heading_anim_tick: 0,
            heading_anim_dir: 0,
        }
    }

    pub fn source_label(&self) -> &'static str {
        self.article
            .source()
            .map(|source| match source {
                Source::Network => "",
                Source::Cache => "cached",
                Source::Prefetch => "prefetched",
                Source::Local => "local",
            })
            .unwrap_or("")
    }
}

#[derive(Debug, Clone)]
pub struct LineEditor {
    pub chars: Vec<char>,
    pub cursor: usize,
}

impl LineEditor {
    pub fn new() -> Self {
        Self {
            chars: Vec::new(),
            cursor: 0,
        }
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
    }

    pub fn insert(&mut self, c: char) {
        self.chars.insert(self.cursor.min(self.chars.len()), c);
        self.cursor = (self.cursor + 1).min(self.chars.len());
    }

    pub fn paste(&mut self, text: &str) {
        for c in text.chars().filter(|c| !c.is_control()) {
            self.insert(c);
        }
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.chars.len());
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.chars.len();
    }

    pub fn delete_word(&mut self) {
        while self.cursor > 0 && self.chars[self.cursor - 1].is_whitespace() {
            self.backspace();
        }
        while self.cursor > 0 && !self.chars[self.cursor - 1].is_whitespace() {
            self.backspace();
        }
    }

    pub fn display_with_cursor(&self) -> String {
        let mut s: String = self.chars[..self.cursor].iter().collect();
        s.push('▏');
        s.extend(&self.chars[self.cursor..]);
        s
    }
}

impl Default for LineEditor {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub text: String,
    pub error: bool,
    pub created: Instant,
}

impl Toast {
    pub fn expired(&self) -> bool {
        self.created.elapsed() > TOAST_TTL
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerMode {
    Search,
    Saved,
    Lists,
    AddToList,
    Theme,
    Navigation,
    ArticleElements,
    Tabs,
    Command,
    History,
    FindInArticle,
}

impl PickerMode {
    pub fn title(&self) -> &'static str {
        match self {
            Self::Search => "🔍 Search Wikipedia",
            Self::Saved => "📚 Saved & offline",
            Self::Lists => "🗂️ Reading lists",
            Self::AddToList => "➕ Add to reading list",
            Self::Theme => "🎨 Themes",
            Self::Navigation => "🧭 Jump to",
            Self::ArticleElements => "📑 Article outline",
            Self::Tabs => "🗂️ Open tabs",
            Self::Command => "⌘ Command palette",
            Self::History => "🕘 History",
            Self::FindInArticle => "🔎 Find in article",
        }
    }
}

/// Filter buckets for the in-article element picker. `[` and `]` cycle them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementFilter {
    RelatedLinks,
    Headings,
    Images,
    Code,
    Audio,
}

impl ElementFilter {
    pub const ALL: [ElementFilter; 5] = [
        ElementFilter::RelatedLinks,
        ElementFilter::Headings,
        ElementFilter::Images,
        ElementFilter::Code,
        ElementFilter::Audio,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::RelatedLinks => "related links",
            Self::Headings => "headings",
            Self::Images => "images",
            Self::Code => "code",
            Self::Audio => "audio",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::RelatedLinks => "󰌹",
            Self::Headings => "󰉫",
            Self::Images => "󰋩",
            Self::Code => "󰅩",
            Self::Audio => "󰎈",
        }
    }

    pub fn next(self) -> Self {
        let index = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        let index = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Self::ALL[(index + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// Category buckets for the merged Saved/Offline picker (`Alt+O`), cycled with
/// `[` and `]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavedFilter {
    All,
    Bookmarks,
    Offline,
}

impl SavedFilter {
    pub const ALL: [SavedFilter; 3] = [
        SavedFilter::All,
        SavedFilter::Bookmarks,
        SavedFilter::Offline,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Bookmarks => "bookmarks",
            Self::Offline => "offline",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::All => "󰈙",
            Self::Bookmarks => "󰃀",
            Self::Offline => "󰇚",
        }
    }

    pub fn next(self) -> Self {
        let index = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        let index = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Self::ALL[(index + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

#[derive(Debug, Clone)]
pub enum PickerAction {
    OpenArticle(String),
    OpenList(i64),
    OpenFeed(NaiveDate),
    CreateList,
    AddToList(i64),
    SetTheme(usize),
    GoTo(Screen),
    /// Scroll the active article to a document line.
    ScrollToLine(u16),
    /// Open a link (article, external, or media) from the outline.
    OpenLink(LinkTarget),
    /// Switch to an open tab.
    SwitchTab(TabId),
    /// Run a named command from the command palette.
    RunCommand(CommandKind),
}

/// Everything runnable from the command palette (`;` / `:`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandKind {
    Search,
    Saved,
    Home,
    History,
    Lists,
    Themes,
    Tabs,
    Calendar,
    ToggleBookmark,
    AddToList,
    Refresh,
    OpenBrowser,
    NextTheme,
    PrevTheme,
    PurgeCache,
    SaveOpenTabsOffline,
    SavePageLinksOffline,
    Help,
    Toc,
    Outline,
    About,
    Welcome,
    ToggleSidebar,
    ToggleZen,
    ZenDimUp,
    ZenDimDown,
    Quit,
}

impl CommandKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Search => "Search Wikipedia",
            Self::Saved => "Saved & offline",
            Self::Home => "Go to Home",
            Self::History => "History",
            Self::Lists => "Reading lists",
            Self::Themes => "Switch theme",
            Self::Tabs => "List open tabs",
            Self::Calendar => "Jump to date",
            Self::ToggleBookmark => "Toggle bookmark",
            Self::AddToList => "Add to reading list",
            Self::Refresh => "Refresh",
            Self::OpenBrowser => "Open in browser",
            Self::NextTheme => "Next theme",
            Self::PrevTheme => "Previous theme",
            Self::PurgeCache => "Purge expired cache",
            Self::SaveOpenTabsOffline => "Save open tabs for offline reading",
            Self::SavePageLinksOffline => "Save linked articles for offline reading",
            Self::Help => "Show help",
            Self::Toc => "Table of contents",
            Self::Outline => "Article outline",
            Self::About => "About gtw",
            Self::Welcome => "Welcome",
            Self::ToggleSidebar => "Toggle sidebar",
            Self::ToggleZen => "Toggle zen mode",
            Self::ZenDimUp => "Increase zen dim",
            Self::ZenDimDown => "Decrease zen dim",
            Self::Quit => "Quit gtw",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Search | Self::Saved | Self::History | Self::Lists => "picker",
            Self::Home => "navigate",
            Self::Themes
            | Self::Tabs
            | Self::Calendar
            | Self::Outline
            | Self::Toc
            | Self::Help
            | Self::About
            | Self::Welcome => "overlay",
            Self::ToggleBookmark
            | Self::AddToList
            | Self::Refresh
            | Self::OpenBrowser
            | Self::SaveOpenTabsOffline
            | Self::SavePageLinksOffline => "article",
            Self::NextTheme
            | Self::PrevTheme
            | Self::PurgeCache
            | Self::ToggleSidebar
            | Self::ToggleZen
            | Self::ZenDimUp
            | Self::ZenDimDown => "action",
            Self::Quit => "quit",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PickerEntry {
    pub label: String,
    pub hint: String,
    pub action: PickerAction,
    pub local: bool,
}

impl PickerEntry {
    pub fn new(label: impl Into<String>, hint: impl Into<String>, action: PickerAction) -> Self {
        Self {
            label: label.into(),
            hint: hint.into(),
            action,
            local: false,
        }
    }

    pub fn local(mut self, local: bool) -> Self {
        self.local = local;
        self
    }
}

#[derive(Debug, Clone)]
pub struct Picker {
    pub mode: PickerMode,
    pub input: LineEditor,
    pub base: Vec<PickerEntry>,
    pub entries: Vec<PickerEntry>,
    pub selected: usize,
    pub loading: bool,
    pub online_req: Option<RequestId>,
    pub error: Option<String>,
    /// Active filter bucket for `PickerMode::ArticleElements`.
    pub element_filter: ElementFilter,
    /// Entries for each element bucket, kept separate from the text filter.
    pub element_base: Vec<(ElementFilter, PickerEntry)>,
    /// Active category for `PickerMode::Saved` (`Alt+O`).
    pub saved_filter: SavedFilter,
    pub saved_base: Vec<(SavedFilter, PickerEntry)>,
    /// Drill-down state for reading lists picker: (list_id, list_name).
    pub drilled_list: Option<(i64, String)>,
}

impl Picker {
    pub fn new(mode: PickerMode) -> Self {
        Self {
            mode,
            input: LineEditor::new(),
            base: Vec::new(),
            entries: Vec::new(),
            selected: 0,
            loading: false,
            online_req: None,
            error: None,
            element_filter: ElementFilter::RelatedLinks,
            element_base: Vec::new(),
            saved_filter: SavedFilter::All,
            saved_base: Vec::new(),
            drilled_list: None,
        }
    }

    /// Rebuild visible entries for the current saved category, then text-filter.
    pub fn apply_saved_filter(&mut self) {
        self.base = self
            .saved_base
            .iter()
            .filter(|(filter, _)| {
                self.saved_filter == SavedFilter::All || *filter == self.saved_filter
            })
            .map(|(_, entry)| entry.clone())
            .collect();
        self.filter();
        self.selected = 0;
    }

    pub fn cycle_saved_filter(&mut self, forward: bool) {
        self.saved_filter = if forward {
            self.saved_filter.next()
        } else {
            self.saved_filter.prev()
        };
        self.apply_saved_filter();
    }

    pub fn set_base(&mut self, entries: Vec<PickerEntry>) {
        self.base = entries;
        self.filter();
    }

    /// Rebuild the visible entries for the current element bucket, then apply
    /// the text filter within it.
    pub fn apply_element_filter(&mut self) {
        self.base = self
            .element_base
            .iter()
            .filter(|(filter, _)| *filter == self.element_filter)
            .map(|(_, entry)| entry.clone())
            .collect();
        self.filter();
        self.selected = 0;
    }

    pub fn cycle_element_filter(&mut self, forward: bool) {
        self.element_filter = if forward {
            self.element_filter.next()
        } else {
            self.element_filter.prev()
        };
        self.apply_element_filter();
    }

    pub fn filter(&mut self) {
        let query = self.input.text().to_lowercase();
        if query.trim().is_empty() {
            self.entries = self.base.clone();
        } else {
            let words: Vec<&str> = query.split_whitespace().collect();
            self.entries = self
                .base
                .iter()
                .filter(|e| {
                    let hay = format!("{} {}", e.label, e.hint).to_lowercase();
                    words.iter().all(|w| hay.contains(w))
                })
                .cloned()
                .collect();
        }
        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
    }

    pub fn select_next(&mut self) {
        if !self.entries.is_empty() {
            self.selected = (self.selected + 1) % self.entries.len();
        }
    }

    pub fn select_prev(&mut self) {
        if !self.entries.is_empty() {
            self.selected = self
                .selected
                .checked_sub(1)
                .unwrap_or(self.entries.len() - 1);
        }
    }

    pub fn selected_entry(&self) -> Option<&PickerEntry> {
        self.entries.get(self.selected)
    }
}

#[derive(Debug, Clone)]
pub struct NewListState {
    pub input: LineEditor,
    pub add_title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overlay {
    None,
    Help,
    Toc,
    #[allow(dead_code)]
    Activity,
    MediaViewer,
    NewList,
    ConfirmDeleteList,
    ConfirmSaveLinks,
    Peek,
    Calendar,
    About,
    Welcome,
}

/// Cursor + reference "today" for the jump-to-date calendar overlay.
#[derive(Debug, Clone, Copy)]
pub struct CalendarState {
    pub cursor: NaiveDate,
    pub today: NaiveDate,
}

impl CalendarState {
    pub fn new(today: NaiveDate) -> Self {
        Self {
            cursor: today,
            today,
        }
    }
}

/// A Ctrl+K preview of the link under the cursor: the target article's summary
/// plus an optional preview image, loaded from the network or cache.
#[derive(Debug, Clone, Default)]
pub struct PeekState {
    pub title: String,
    pub target: Option<LinkTarget>,
    pub summary: Option<String>,
    pub image: Option<String>,
    pub req: Option<RequestId>,
    pub error: Option<String>,
    pub loading: bool,
    pub scroll: u16,
}

/// Preview pane used by the Alt+e outline picker. Article-link previews fetch
/// a summary in the background; images reuse the queue/media store; code and
/// audio render locally (no network).
#[derive(Debug, Clone, Default)]
pub struct PickerPreview {
    pub req: Option<RequestId>,
    pub title: String,
    pub summary: Option<String>,
    pub image: Option<String>,
    pub error: Option<String>,
    pub loading: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ListPickerPreview {
    pub list_id: Option<i64>,
    pub items: Loadable<Vec<(String, Option<String>)>>,
}

/// Floating in-page search state.
#[derive(Debug, Clone)]
pub struct FinderState {
    pub input: LineEditor,
    /// Document line indices that contain the query.
    pub matches: Vec<usize>,
    pub current: usize,
}

impl FinderState {}

#[derive(Debug, Clone)]
pub struct Hover {
    pub target: LinkTarget,
    pub x: u16,
    pub y: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HitAction {
    Sidebar(Screen),
    FeedItem {
        section: usize,
        item: usize,
    },
    FeedPrev,
    FeedNext,
    OpenCalendar,
    ResumeLastRead,
    CalendarDay(NaiveDate),
    CalendarMonth(i32),
    ArticleLink(LinkTarget),
    ArticleMedia(String),
    Toc(usize),
    PickerEntry(usize),
    #[allow(dead_code)]
    PickerNewList,
    PickerClose,
    PickerElementFilter(ElementFilter),
    BookmarkRow(usize),
    HistoryRow(usize),
    ListRow(usize),
    ListOpen(i64),
    ListDelete(i64),
    ListItemRow(usize),
    CloseOverlay,
    HelpClose,
    ActivityClose,
    PeekClose,
    MediaPlayPause,
    MediaSeek(f64),
    NewListSubmit,
    ConfirmDelete(bool),
    ConfirmSaveLinks(bool),
}

#[derive(Debug, Clone)]
pub struct HitRegion {
    pub area: Rect,
    pub action: HitAction,
    pub z: u8,
}

impl HitRegion {
    pub fn contains(&self, x: u16, y: u16) -> bool {
        x >= self.area.x
            && x < self.area.x.saturating_add(self.area.width)
            && y >= self.area.y
            && y < self.area.y.saturating_add(self.area.height)
    }
}

pub struct AppState {
    pub screen: Screen,
    pub tabs: Vec<Tab>,
    pub active_tab: Option<TabId>,
    pub home: Loadable<Feed>,
    pub feed_date: NaiveDate,
    pub feed_req: RequestId,
    pub feed_section: usize,
    pub feed_item: usize,
    pub feed_scroll: u16,
    /// Cached trending (Most read) queue for the current feed date.
    /// Displayed entries are taken from the front; opened entries are removed
    /// so the next items slide in dynamically.
    pub trending_pool: Vec<String>,
    pub trending_consumed: std::collections::HashSet<String>,
    pub trending_feed_date: Option<NaiveDate>,
    pub article_view_height: u16,
    pub list_view_height: u16,

    pub search_req: RequestId,
    pub search_results: Loadable<SearchResults>,
    pub search_due: Option<Instant>,

    pub bookmarks: Loadable<Vec<Bookmark>>,
    pub history: Loadable<Vec<HistoryEntry>>,
    pub lists: Loadable<Vec<ReadingList>>,
    pub list_items: Loadable<Vec<String>>,
    pub library: Loadable<LibrarySnapshot>,
    pub active_list: Option<i64>,
    pub pending_list_add: Option<String>,

    pub bookmark_index: usize,
    pub history_index: usize,
    pub list_index: usize,
    pub list_item_index: usize,

    pub picker: Option<Picker>,
    pub overlay: Overlay,
    pub peek: PeekState,
    pub picker_preview: PickerPreview,
    pub list_picker_preview: ListPickerPreview,
    pub finder: Option<FinderState>,
    pub calendar: CalendarState,
    /// Saved theme index captured when the theme picker opens, so `esc` can
    /// restore it after a live, unsaved preview.
    pub theme_revert: Option<usize>,
    pub new_list: Option<NewListState>,
    pub confirm_list: Option<i64>,
    pub confirm_save_links: Option<Vec<String>>,
    pub media_viewer: Option<MediaSpec>,
    pub help_scroll: u16,
    pub toc_index: usize,
    /// Show table of contents sidebar alongside the article on wide terminals.
    pub show_toc_sidebar: bool,
    /// Show the left navigation sidebar.
    pub show_nav_sidebar: bool,
    /// Zen reading mode: hide chrome and dim non-focus content.
    pub zen_mode: bool,
    /// Zen dim strength in [0.0, 1.0].
    pub zen_dim: f32,
    /// Number of leading article lines kept bright in zen mode.
    pub zen_lines: u16,
    pub about_scroll: usize,
    pub welcome_scroll: usize,
    pub welcome_changelog: Vec<String>,
    pub zen_focus: Option<Rect>,
    /// Index into the active document's `links` for vim-style link jumping.
    pub link_cursor: Option<usize>,

    pub theme_idx: usize,
    pub themes: Vec<ThemeEntry>,
    pub images: HashMap<String, Loadable<DecodedMedia>>,
    pub math_images: HashMap<String, Loadable<DecodedMedia>>,
    pub audio: AudioState,
    pub video: VideoState,

    pub activity: ActivityCenter,
    pub toast: Option<Toast>,
    pub hover: Option<Hover>,
    pub auto_peek_focus_target: Option<LinkTarget>,
    pub auto_peek_focus_since: Instant,
    pub auto_peek_focus_done: bool,
    pub last_click: Option<(Instant, u16, u16)>,
    pub hitmap: Vec<HitRegion>,
    pub pending_cmds: Vec<Cmd>,

    pub should_quit: bool,
    pub offline: bool,
    pub config: Config,
    pub width: u16,
    pub height: u16,
    pub tick: u64,
    pub last_saved_theme: Option<String>,
    pub debug_status: String,
    pub pane_focus: PaneFocus,
    pub nav_index: usize,
    pub last_read: Option<(String, u16, usize)>,
}

impl AppState {
    pub fn new(config: Config, offline: bool) -> Self {
        let themes = crate::render::theme::load_bundled_themes();
        let configured_theme = config.theme.name.to_lowercase();
        let theme_idx = themes
            .iter()
            .position(|t| t.name.to_lowercase() == configured_theme)
            .unwrap_or(0);
        let today = Local::now().date_naive();
        let mut state = Self {
            screen: Screen::Home,
            tabs: Vec::new(),
            active_tab: None,
            home: Loadable::Idle,
            feed_date: today,
            feed_req: RequestId::new(),
            feed_section: 0,
            feed_item: 0,
            feed_scroll: 0,
            trending_pool: Vec::new(),
            trending_consumed: std::collections::HashSet::new(),
            trending_feed_date: None,
            article_view_height: 20,
            list_view_height: 20,
            search_req: RequestId::new(),
            search_results: Loadable::Idle,
            search_due: None,
            bookmarks: Loadable::Idle,
            history: Loadable::Idle,
            lists: Loadable::Idle,
            list_items: Loadable::Idle,
            library: Loadable::Idle,
            active_list: None,
            pending_list_add: None,
            bookmark_index: 0,
            history_index: 0,
            list_index: 0,
            list_item_index: 0,
            picker: None,
            overlay: Overlay::None,
            peek: PeekState::default(),
            picker_preview: PickerPreview::default(),
            list_picker_preview: ListPickerPreview::default(),
            finder: None,
            calendar: CalendarState::new(today),
            theme_revert: None,
            new_list: None,
            confirm_list: None,
            confirm_save_links: None,
            media_viewer: None,
            help_scroll: 0,
            toc_index: 0,
            show_toc_sidebar: false,
            show_nav_sidebar: true,
            zen_mode: false,
            zen_dim: 0.45,
            zen_lines: 10,
            about_scroll: 0,
            welcome_scroll: 0,
            welcome_changelog: load_welcome_changelog(),
            zen_focus: None,
            link_cursor: None,
            theme_idx,
            themes,
            images: HashMap::new(),
            math_images: HashMap::new(),
            audio: AudioState::default(),
            video: VideoState::default(),
            activity: ActivityCenter::new(),
            toast: None,
            hover: None,
            auto_peek_focus_target: None,
            auto_peek_focus_since: Instant::now(),
            auto_peek_focus_done: false,
            last_click: None,
            hitmap: Vec::new(),
            pending_cmds: Vec::new(),
            should_quit: false,
            offline: offline || config.general.offline,
            config,
            width: 100,
            height: 30,
            tick: 0,
            last_saved_theme: None,
            debug_status: String::new(),
            pane_focus: PaneFocus::Content,
            nav_index: 0,
            last_read: None,
        };
        if state.offline {
            state.debug_status = "offline mode".to_string();
        }
        state
    }

    pub fn current_theme(&self) -> &ThemeEntry {
        self.themes
            .get(self.theme_idx)
            .or_else(|| self.themes.first())
            .expect("bundled themes")
    }

    pub fn theme(&self) -> AppTheme {
        self.current_theme().theme
    }

    pub const NAV_ITEMS: [(Screen, &str, &str); 4] = [
        (Screen::Home, "󰈙", "Feed"),
        (Screen::Bookmarks, "󰃀", "Saved"),
        (Screen::History, "󰋚", "History"),
        (Screen::Lists, "󰉋", "Lists"),
    ];

    pub fn cycle_pane_focus(&mut self, forward: bool) {
        self.pane_focus = match (self.pane_focus, forward) {
            (PaneFocus::Content, _) => PaneFocus::Nav,
            (PaneFocus::Nav, _) => PaneFocus::Content,
        };
    }

    pub fn sync_nav_index(&mut self) {
        let target = match self.screen {
            Screen::ListDetail => Screen::Lists,
            other => other,
        };
        if let Some(i) = Self::NAV_ITEMS.iter().position(|(s, _, _)| *s == target) {
            self.nav_index = i;
        }
    }

    pub fn nav_select_next(&mut self, delta: i32) {
        let len = Self::NAV_ITEMS.len() as i32;
        let cur = self.nav_index as i32;
        self.nav_index = (cur + delta).rem_euclid(len) as usize;
    }

    pub fn activate_nav_selection(&mut self) -> Vec<Cmd> {
        let screen = Self::NAV_ITEMS
            .get(self.nav_index)
            .map(|(s, _, _)| *s)
            .unwrap_or(Screen::Home);
        self.pane_focus = PaneFocus::Content;
        self.set_screen(screen)
    }

    pub fn is_light(&self) -> bool {
        self.current_theme().light
    }

    /// Images/math thumbnails enabled (and not in `no_image` mode).
    pub fn images_enabled(&self) -> bool {
        self.config.media.enabled && !self.config.media.no_image
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.active_tab
            .and_then(|id| self.tabs.iter().find(|t| t.id == id))
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active_tab?;
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn update_article_heading_anim(&mut self) {
        let Some(tab_id) = self.active_tab else {
            return;
        };
        let (scroll, title, heading) = {
            let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
                return;
            };
            if tab.scroll == 0 {
                return;
            }
            let heading = tab
                .doc
                .as_ref()
                .and_then(|doc| {
                    let s = tab.scroll;
                    doc.toc
                        .iter()
                        .rev()
                        .find(|entry| entry.line <= s)
                        .map(|entry| entry.title.clone())
                })
                .unwrap_or_else(|| tab.title.clone());
            (tab.scroll, tab.title.clone(), heading)
        };
        let tick = self.tick;
        let dir_info = if let Some(t) = self.tabs.iter().find(|t| t.id == tab_id) {
            if t.heading_text != heading {
                let dir = if let Some(doc) = t.doc.as_ref() {
                    let old_i = doc.toc.iter().position(|e| e.title == t.heading_text);
                    let new_i = doc.toc.iter().position(|e| e.title == heading);
                    match (old_i, new_i) {
                        (Some(o), Some(n)) if n < o => -1,
                        _ => 1,
                    }
                } else {
                    1
                };
                Some((dir, true, false))
            } else if t.heading_text.is_empty() {
                Some((0, false, true))
            } else {
                None
            }
        } else {
            None
        };
        let Some((dir, need_update, need_init)) = dir_info else {
            let _ = (scroll, title);
            return;
        };
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            if need_init {
                t.heading_text = heading;
            } else if need_update {
                t.heading_prev = t.heading_text.clone();
                t.heading_text = heading;
                t.heading_anim_tick = tick;
                t.heading_anim_dir = dir;
            }
        }
    }

    pub fn set_screen(&mut self, screen: Screen) -> Vec<Cmd> {
        if self.screen == Screen::Article && screen != Screen::Article {
            self.remember_last_read();
        }
        self.screen = screen;
        self.overlay = Overlay::None;
        self.picker = None;
        self.sync_nav_index();
        let mut cmds = Vec::new();
        match screen {
            Screen::Home => {
                if self.home.value().is_none() {
                    cmds.extend(self.load_feed(self.feed_date, false));
                }
            }
            Screen::Bookmarks => cmds.push(Cmd::LoadBookmarks),
            Screen::History => cmds.push(Cmd::LoadHistory),
            Screen::Lists | Screen::ListDetail => {
                cmds.push(Cmd::LoadLists);
                cmds.push(Cmd::LoadLibrary);
            }
            _ => {}
        }
        cmds
    }

    pub fn bootstrap(&mut self) -> Vec<Cmd> {
        let mut cmds = vec![
            Cmd::LoadBookmarks,
            Cmd::LoadHistory,
            Cmd::LoadLists,
            Cmd::LoadLibrary,
            Cmd::PurgeCache,
        ];
        if !self.config.general.offline || self.config.general.restore_session {
            // always attempt to restore tabs if enabled; feed date may be restored too
        }
        if self.tabs.is_empty() {
            cmds.extend(self.restore_session());
        }
        cmds.extend(self.load_feed(self.feed_date, false));
        self.start_activity(
            RequestId(0),
            ActivityKind::Cache,
            "library",
            SurfaceId::Other,
            false,
        );
        cmds
    }

    fn start_activity(
        &mut self,
        req: RequestId,
        kind: ActivityKind,
        label: impl Into<String>,
        surface: SurfaceId,
        cancellable: bool,
    ) {
        let label = label.into();
        self.activity.push(Activity {
            id: req,
            kind,
            label,
            surface,
            priority: Priority::Interactive,
            progress: None,
            cancellable,
            started_at: Instant::now(),
            cancel: tokio_util::sync::CancellationToken::new(),
        });
    }

    fn finish_activity(&mut self, req: RequestId) {
        self.activity.remove(req);
    }

    /// Stop spinners whose request never produced a message. Anything older
    /// than `ACTIVITY_TIMEOUT` is dropped and the matching loading surface is
    /// flipped to a failed/timeout state so the user can retry.
    fn prune_stale_activity(&mut self) {
        let cutoff = ACTIVITY_TIMEOUT;
        let stale: Vec<RequestId> = self
            .activity
            .activities
            .iter()
            .filter(|activity| activity.started_at.elapsed() > cutoff)
            .map(|activity| activity.id)
            .collect();
        if stale.is_empty() {
            return;
        }
        for req in stale {
            self.activity.remove(req);
        }
        if let Loadable::Loading { started_at, .. } | Loadable::Refreshing { started_at, .. } =
            &self.home
            && started_at.elapsed() > Duration::from_secs(LOADING_TIMEOUT_SECS)
        {
            let err = LoadError::new(
                crate::core::LoadErrorKind::Network,
                "feed request timed out — press r to retry",
            );
            self.home = match self.home.value_arc() {
                Some(prev) => Loadable::failed_with(err, Some(prev)),
                None => Loadable::failed(err),
            };
        }
    }

    pub fn load_feed(&mut self, date: NaiveDate, refresh: bool) -> Vec<Cmd> {
        let req = RequestId::new();
        self.feed_req = req;
        self.feed_date = date;
        if let Some(prev) = self.home.value_arc() {
            self.home.begin_refresh(prev);
        } else {
            self.home = Loadable::Loading {
                stage: LoadStage::Connecting,
                progress: None,
                started_at: Instant::now(),
                previous: None,
                cancel: tokio_util::sync::CancellationToken::new(),
            };
        }
        self.start_activity(
            req,
            ActivityKind::FetchArticle,
            format!("feed {date}"),
            SurfaceId::Home,
            true,
        );
        vec![Cmd::LoadFeed { req, date, refresh }]
    }

    pub fn feed_next(&mut self) -> Vec<Cmd> {
        let date = self.feed_date.succ_opt().unwrap_or(self.feed_date);
        self.load_feed(date, false)
    }

    pub fn feed_prev(&mut self) -> Vec<Cmd> {
        let date = self.feed_date.pred_opt().unwrap_or(self.feed_date);
        self.load_feed(date, false)
    }

    /// Open the jump-to-date calendar, seeded at the current feed date.
    pub fn open_calendar(&mut self) {
        let today = Local::now().date_naive();
        self.calendar = CalendarState {
            cursor: self.feed_date,
            today,
        };
        self.overlay = Overlay::Calendar;
        self.picker = None;
    }

    /// Open the feed for a specific date chosen from the calendar.
    pub fn jump_to_date(&mut self, date: NaiveDate) -> Vec<Cmd> {
        self.overlay = Overlay::None;
        let date = if date > Local::now().date_naive() {
            Local::now().date_naive()
        } else {
            date
        };
        self.screen = Screen::Home;
        self.load_feed(date, false)
    }

    pub fn calendar_move(&mut self, days: i64) {
        if let Some(next) = self
            .calendar
            .cursor
            .checked_add_signed(chrono::Duration::days(days))
        {
            self.calendar.cursor = next;
        }
    }

    pub fn calendar_move_months(&mut self, months: i32) {
        let mut year = self.calendar.cursor.year();
        let mut month = self.calendar.cursor.month0() as i32 + months;
        while month < 0 {
            month += 12;
            year -= 1;
        }
        while month > 11 {
            month -= 12;
            year += 1;
        }
        let day = self.calendar.cursor.day();
        let last = days_in_month(year, month as u32 + 1);
        let date = NaiveDate::from_ymd_opt(year, month as u32 + 1, day.min(last));
        if let Some(date) = date {
            self.calendar.cursor = date;
        }
    }

    fn create_tab(&mut self, title: impl Into<String>) -> TabId {
        let tab = Tab::new(title);
        let id = tab.id;
        self.tabs.push(tab);
        self.active_tab = Some(id);
        id
    }

    pub fn open_article(&mut self, title: impl Into<String>, new_tab: bool) -> Vec<Cmd> {
        let title = title.into().trim().to_string();
        if title.is_empty() {
            return vec![];
        }
        let key = title.to_lowercase();
        if let Some(existing) = self
            .tabs
            .iter()
            .find(|t| t.title.trim().to_lowercase() == key)
            .map(|t| t.id)
        {
            if self.active_tab == Some(existing) && !matches!(self.screen, Screen::Home) {
                // Already viewing this tab; refresh-like reopen is a no-op here.
                self.screen = Screen::Article;
                self.overlay = Overlay::None;
                return vec![];
            }
            return self.switch_tab(existing);
        }
        let active_exists = self.active_tab.is_some();
        let tab_id = if !new_tab && !matches!(self.screen, Screen::Home) && active_exists {
            self.active_tab.unwrap()
        } else {
            self.create_tab(title.clone())
        };
        let req = RequestId::new();
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.title = title.clone();
            tab.request = req;
            tab.scroll = 0;
            tab.doc = None;
            tab.doc_width = 0;
            tab.summary.clear();
            tab.media.clear();
            tab.article = Loadable::Loading {
                stage: LoadStage::Connecting,
                progress: None,
                started_at: Instant::now(),
                previous: None,
                cancel: tokio_util::sync::CancellationToken::new(),
            };
        }
        self.active_tab = Some(tab_id);
        self.screen = Screen::Article;
        self.overlay = Overlay::None;
        self.picker = None;
        self.hover = None;
        self.start_activity(
            req,
            ActivityKind::FetchArticle,
            title.clone(),
            SurfaceId::Article,
            true,
        );
        vec![Cmd::LoadArticle {
            req,
            tab: tab_id,
            title,
            refresh: false,
        }]
    }

    pub fn refresh_article(&mut self) -> Vec<Cmd> {
        let Some(tab) = self.active_tab() else {
            return vec![];
        };
        let title = tab.title.clone();
        let req = RequestId::new();
        let tab_id = tab.id;
        let previous = tab.article.value_arc();
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.request = req;
            tab.article = match previous {
                Some(prev) => Loadable::Refreshing {
                    stage: LoadStage::Connecting,
                    progress: None,
                    previous: prev,
                    started_at: Instant::now(),
                    cancel: tokio_util::sync::CancellationToken::new(),
                },
                None => Loadable::Loading {
                    stage: LoadStage::Connecting,
                    progress: None,
                    started_at: Instant::now(),
                    previous: None,
                    cancel: tokio_util::sync::CancellationToken::new(),
                },
            };
        }
        self.start_activity(
            req,
            ActivityKind::FetchArticle,
            title.clone(),
            SurfaceId::Article,
            true,
        );
        vec![Cmd::LoadArticle {
            req,
            tab: tab_id,
            title,
            refresh: true,
        }]
    }

    pub fn close_tab(&mut self, id: TabId) {
        let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        if self.tabs[pos].pinned {
            self.toast("pinned tabs cannot be closed", true);
            return;
        }
        self.tabs.remove(pos);
        if self.active_tab == Some(id) {
            let next = self
                .tabs
                .get(pos.saturating_sub(1))
                .or_else(|| self.tabs.first())
                .map(|t| t.id);
            self.active_tab = next;
            if self.active_tab.is_none() {
                self.screen = Screen::Home;
            }
        }
    }

    pub fn toggle_tab_pin(&mut self, id: TabId) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.pinned = !tab.pinned;
            let msg = if tab.pinned {
                "tab pinned"
            } else {
                "tab unpinned"
            };
            self.toast(msg, false);
        }
    }

    pub fn switch_tab(&mut self, id: TabId) -> Vec<Cmd> {
        if !self.tabs.iter().any(|t| t.id == id) {
            return vec![];
        }
        if self.active_tab != Some(id) {
            self.release_inactive_tab_resources();
        }
        self.active_tab = Some(id);
        self.screen = Screen::Article;
        self.overlay = Overlay::None;

        // Lazy-load tabs that were restored but never fetched.
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return vec![];
        };
        let should_load = matches!(tab.article, Loadable::Idle)
            && !tab.title.trim().is_empty()
            && tab.doc.is_none();
        if !should_load {
            return vec![];
        }
        let req = RequestId::new();
        let title = tab.title.clone();
        tab.request = req;
        tab.article = Loadable::Loading {
            stage: LoadStage::Connecting,
            progress: None,
            started_at: Instant::now(),
            previous: None,
            cancel: tokio_util::sync::CancellationToken::new(),
        };
        self.start_activity(
            req,
            ActivityKind::FetchArticle,
            title.clone(),
            SurfaceId::Article,
            true,
        );
        vec![Cmd::LoadArticle {
            req,
            tab: id,
            title,
            refresh: false,
        }]
    }

    fn release_inactive_tab_resources(&mut self) {
        let active = self.active_tab;
        for tab in &mut self.tabs {
            if Some(tab.id) != active {
                tab.doc = None;
                tab.doc_width = 0;
            }
        }
    }

    pub fn open_search_picker(&mut self) -> Vec<Cmd> {
        let mut picker = Picker::new(PickerMode::Search);
        let entries = self.offline_entries();
        picker.set_base(entries);
        self.picker = Some(picker);
        self.overlay = Overlay::None;
        if self.library.value().is_none() {
            vec![Cmd::LoadLibrary]
        } else {
            vec![]
        }
    }

    /// Merged Saved (bookmarks) + Offline (cached) picker (`Alt+O`).
    /// `[`/`]` toggle categories.
    pub fn open_saved_picker(&mut self) -> Vec<Cmd> {
        let mut picker = Picker::new(PickerMode::Saved);
        picker.saved_base = self.saved_picker_entries();
        picker.apply_saved_filter();
        self.picker = Some(picker);
        self.overlay = Overlay::None;
        vec![Cmd::LoadLibrary, Cmd::LoadBookmarks, Cmd::LoadHistory]
    }

    pub fn open_history_picker(&mut self) -> Vec<Cmd> {
        let mut picker = Picker::new(PickerMode::History);
        let entries = self
            .history
            .value()
            .map(|h| {
                h.iter()
                    .map(|entry| {
                        PickerEntry::new(
                            entry.title.clone(),
                            relative_time(entry.visited_at),
                            PickerAction::OpenArticle(entry.title.clone()),
                        )
                        .local(true)
                    })
                    .collect()
            })
            .unwrap_or_default();
        picker.set_base(entries);
        self.picker = Some(picker);
        self.overlay = Overlay::None;
        vec![Cmd::LoadHistory]
    }

    pub fn open_lists_picker(&mut self) -> Vec<Cmd> {
        let mut picker = Picker::new(PickerMode::Lists);
        picker.set_base(self.list_entries());
        self.picker = Some(picker);
        self.overlay = Overlay::None;
        let mut cmds = vec![Cmd::LoadLists];
        cmds.extend(self.refresh_picker_preview());
        cmds
    }

    pub fn open_add_to_list(&mut self, title: String) -> Vec<Cmd> {
        self.pending_list_add = Some(title);
        let mut picker = Picker::new(PickerMode::AddToList);
        let mut entries = self.list_entries();
        for entry in &mut entries {
            if let PickerAction::OpenList(id) = entry.action {
                entry.action = PickerAction::AddToList(id);
            }
        }
        picker.set_base(entries);
        self.picker = Some(picker);
        self.overlay = Overlay::None;
        let mut cmds = vec![Cmd::LoadLists];
        cmds.extend(self.refresh_picker_preview());
        cmds
    }

    pub fn open_theme_picker(&mut self) -> Vec<Cmd> {
        // Snapshot the active palette so `esc` can restore it after a live,
        // unsaved preview.
        self.theme_revert = Some(self.theme_idx);
        let mut picker = Picker::new(PickerMode::Theme);
        picker.set_base(self.theme_entries());
        self.picker = Some(picker);
        self.overlay = Overlay::None;
        vec![]
    }

    /// Apply the highlighted palette to the whole UI immediately (preview only;
    /// persisting happens on `enter`).
    pub fn preview_picker_theme(&mut self) {
        let Some(picker) = self.picker.as_ref() else {
            return;
        };
        if picker.mode != PickerMode::Theme {
            return;
        }
        let Some(entry) = picker.selected_entry() else {
            return;
        };
        if let PickerAction::SetTheme(idx) = entry.action
            && idx < self.themes.len()
            && idx != self.theme_idx
        {
            self.theme_idx = idx;
            self.invalidate_layout();
        }
    }

    /// Restore the palette captured when the theme picker was opened.
    pub fn revert_picker_theme(&mut self) {
        if let Some(idx) = self.theme_revert.take()
            && idx < self.themes.len()
            && idx != self.theme_idx
        {
            self.theme_idx = idx;
            self.invalidate_layout();
        }
    }

    /// Floating replacement for the old left sidebar: one picker that jumps to
    /// every top-level destination.
    pub fn open_nav_picker(&mut self) -> Vec<Cmd> {
        let entries = vec![
            PickerEntry::new(
                "Home",
                "daily Wikipedia feed",
                PickerAction::GoTo(Screen::Home),
            ),
            PickerEntry::new(
                "Saved",
                "bookmarked articles",
                PickerAction::GoTo(Screen::Bookmarks),
            ),
            PickerEntry::new(
                "History",
                "recently read",
                PickerAction::GoTo(Screen::History),
            ),
            PickerEntry::new(
                "Reading lists",
                "curated collections",
                PickerAction::GoTo(Screen::Lists),
            ),
            PickerEntry::new(
                "Themes",
                "switch palette",
                PickerAction::RunCommand(CommandKind::Themes),
            ),
        ];
        let mut picker = Picker::new(PickerMode::Navigation);
        picker.set_base(entries);
        self.picker = Some(picker);
        self.overlay = Overlay::None;
        vec![]
    }

    /// Build the in-article element picker from the active document: related
    /// links, headings, images, code and audio, cycled with `[` and `]`.
    pub fn open_element_picker(&mut self) -> Vec<Cmd> {
        if self.active_tab().and_then(|tab| tab.doc.as_ref()).is_none() {
            self.toast("article is still laying out", true);
            return vec![];
        }
        // Build the buckets in a borrowed scope so `self` is free to mutate
        // once the picker is installed.
        let element_base = {
            let doc = self
                .active_tab()
                .and_then(|tab| tab.doc.as_ref())
                .expect("checked above");
            let mut element_base: Vec<(ElementFilter, PickerEntry)> = Vec::new();
            for link in doc.links.iter() {
                let bucket = match link.target.kind {
                    LinkKind::Article | LinkKind::External => ElementFilter::RelatedLinks,
                    LinkKind::Media => ElementFilter::Audio,
                    LinkKind::Citation => continue,
                };
                let detail = match link.target.kind {
                    LinkKind::Article => format!("line {} · article", link.line + 1),
                    LinkKind::External => format!("line {} · web", link.line + 1),
                    LinkKind::Media => format!("line {} · media", link.line + 1),
                    LinkKind::Citation => String::new(),
                };
                element_base.push((
                    bucket,
                    PickerEntry::new(
                        link.target.label.clone(),
                        detail,
                        PickerAction::OpenLink(link.target.clone()),
                    ),
                ));
            }
            for entry in &doc.toc {
                element_base.push((
                    ElementFilter::Headings,
                    PickerEntry::new(
                        entry.title.clone(),
                        format!("line {} · h{}", entry.line + 1, entry.level),
                        PickerAction::ScrollToLine(entry.line),
                    ),
                ));
            }
            for placement in &doc.media {
                let bucket = match placement.kind {
                    MediaKind::Audio | MediaKind::Video => ElementFilter::Audio,
                    _ => ElementFilter::Images,
                };
                element_base.push((
                    bucket,
                    PickerEntry::new(
                        if placement.alt.is_empty() {
                            placement.kind.to_string()
                        } else {
                            placement.alt.clone()
                        },
                        format!("line {} · {}", placement.line + 1, placement.kind),
                        PickerAction::ScrollToLine(placement.line as u16),
                    ),
                ));
            }
            for code in &doc.code {
                element_base.push((
                    ElementFilter::Code,
                    PickerEntry::new(
                        code.label.clone(),
                        format!("line {} · {} lines", code.line + 1, code.lines),
                        PickerAction::ScrollToLine(code.line),
                    ),
                ));
            }
            element_base
        };

        // Collapse repeats: a link/heading/image often appears many times.
        let element_base = dedupe_elements(element_base);

        let mut picker = Picker::new(PickerMode::ArticleElements);
        picker.element_base = element_base;
        picker.apply_element_filter();
        self.picker = Some(picker);
        self.overlay = Overlay::None;
        self.refresh_picker_preview()
    }

    /// Picker over the currently open tabs (`Alt+``).
    pub fn open_tabs_picker(&mut self) -> Vec<Cmd> {
        if self.tabs.is_empty() {
            self.toast("no open tabs", true);
            return vec![];
        }
        let mut picker = Picker::new(PickerMode::Tabs);
        picker.set_base(self.tab_entries());
        self.picker = Some(picker);
        self.overlay = Overlay::None;
        vec![]
    }

    fn tab_entries(&self) -> Vec<PickerEntry> {
        self.tabs
            .iter()
            .map(|tab| {
                let active = self.active_tab == Some(tab.id);
                let source = tab.source_label();
                let mut hint = source.to_string();
                if tab.pinned {
                    if !hint.is_empty() {
                        hint.push_str(" · ");
                    }
                    hint.push_str("pinned");
                }
                PickerEntry::new(
                    format!(
                        "{}{}{}",
                        if active { "● " } else { "  " },
                        if tab.pinned { "󰐃 " } else { "" },
                        tab.title
                    ),
                    hint,
                    PickerAction::SwitchTab(tab.id),
                )
            })
            .collect()
    }

    /// The `;` / `:` command palette: navigation destinations and runnable
    /// actions in one searchable list.
    pub fn open_command_palette(&mut self) -> Vec<Cmd> {
        let commands = [
            CommandKind::Search,
            CommandKind::Saved,
            CommandKind::Home,
            CommandKind::History,
            CommandKind::Lists,
            CommandKind::Themes,
            CommandKind::Tabs,
            CommandKind::Calendar,
            CommandKind::ToggleBookmark,
            CommandKind::AddToList,
            CommandKind::Refresh,
            CommandKind::OpenBrowser,
            CommandKind::SaveOpenTabsOffline,
            CommandKind::SavePageLinksOffline,
            CommandKind::NextTheme,
            CommandKind::PrevTheme,
            CommandKind::PurgeCache,
            CommandKind::Help,
            CommandKind::Toc,
            CommandKind::Outline,
            CommandKind::About,
            CommandKind::Welcome,
            CommandKind::ToggleSidebar,
            CommandKind::ToggleZen,
            CommandKind::ZenDimUp,
            CommandKind::ZenDimDown,
            CommandKind::Quit,
        ];
        let entries = commands
            .into_iter()
            .map(|command| {
                PickerEntry::new(
                    command.label(),
                    command.hint(),
                    PickerAction::RunCommand(command),
                )
            })
            .collect();
        let mut picker = Picker::new(PickerMode::Command);
        picker.set_base(entries);
        self.picker = Some(picker);
        self.overlay = Overlay::None;
        vec![]
    }

    /// The element bucket + entry behind the currently selected outline row.
    pub fn selected_element(&self) -> Option<(ElementFilter, PickerEntry)> {
        let picker = self.picker.as_ref()?;
        let selected = picker.selected_entry()?;
        let selected_key = format!("{}|{:?}", selected.label, selected.action);
        picker
            .element_base
            .iter()
            .find(|(_, entry)| format!("{}|{:?}", entry.label, entry.action) == selected_key)
            .cloned()
    }

    /// Kick a summary fetch for the selected outline entry when it is a
    /// related article link. Called after opening the outline and on every
    /// selection change; results land in `picker_preview` or list preview state.
    pub fn refresh_picker_preview(&mut self) -> Vec<Cmd> {
        let mode = self.picker.as_ref().map(|p| p.mode.clone());
        if matches!(mode, Some(PickerMode::Lists) | Some(PickerMode::AddToList)) {
            let list_id = self.picker.as_ref().and_then(|p| {
                p.selected_entry().and_then(|e| match &e.action {
                    PickerAction::OpenList(id) | PickerAction::AddToList(id) => Some(*id),
                    _ => None,
                })
            });
            let Some(list_id) = list_id else {
                self.list_picker_preview = ListPickerPreview::default();
                return vec![];
            };
            if self.list_picker_preview.list_id == Some(list_id) {
                return vec![];
            }
            self.list_picker_preview = ListPickerPreview {
                list_id: Some(list_id),
                items: Loadable::Loading {
                    stage: crate::core::LoadStage::Connecting,
                    progress: None,
                    previous: None,
                    started_at: Instant::now(),
                    cancel: tokio_util::sync::CancellationToken::new(),
                },
            };
            return vec![Cmd::LoadListPreview { list_id }];
        }
        if mode != Some(PickerMode::ArticleElements) {
            return vec![];
        }
        let Some((filter, entry)) = self.selected_element() else {
            self.picker_preview = PickerPreview::default();
            return vec![];
        };
        match filter {
            ElementFilter::RelatedLinks => {
                if let PickerAction::OpenLink(target) = &entry.action
                    && target.kind == LinkKind::Article
                {
                    // Ignore re-fetches while a preview for the same link loads.
                    if self.picker_preview.loading && self.picker_preview.title == target.label {
                        return vec![];
                    }
                    let req = RequestId::new();
                    self.picker_preview = PickerPreview {
                        req: Some(req),
                        title: target.label.clone(),
                        loading: true,
                        ..Default::default()
                    };
                    self.start_activity(
                        req,
                        ActivityKind::FetchArticle,
                        format!("preview {}", target.target),
                        SurfaceId::Article,
                        true,
                    );
                    return vec![Cmd::LoadPeek {
                        req,
                        title: target.target.clone(),
                    }];
                }
                self.picker_preview = PickerPreview::default();
                vec![]
            }
            _ => {
                // Images, code and audio render from the document itself; no
                // network fetch needed.
                self.picker_preview = PickerPreview::default();
                vec![]
            }
        }
    }

    /// `p` in the outline picker: play/pause the audio attached to the
    /// selected entry.
    pub fn toggle_outline_audio(&mut self) -> Vec<Cmd> {
        let Some((filter, entry)) = self.selected_element() else {
            return vec![];
        };
        if filter != ElementFilter::Audio {
            self.toast("the selected entry is not audio", true);
            return vec![];
        }
        let line = match entry.action {
            PickerAction::ScrollToLine(line) => line,
            _ => {
                self.toast("this audio entry has no document anchor", true);
                return vec![];
            }
        };
        let Some(tab) = self.active_tab() else {
            return vec![];
        };
        let placement = tab
            .doc
            .as_ref()
            .and_then(|doc| {
                doc.media
                    .iter()
                    .find(|placement| placement.line as u16 == line)
            })
            .cloned();
        let Some(placement) = placement else {
            self.toast("audio is still laying out", true);
            return vec![];
        };
        let (kind, url) = parse_media_key(&placement.key);
        let key = format!("{kind}:{url}");
        if self.audio.key.as_deref() == Some(key.as_str()) && self.audio.data.is_some() {
            return self.toggle_audio_playback();
        }
        let mut spec = MediaSpec::new(url, kind);
        spec.title = placement.alt.clone();
        self.queue_media(&spec);
        // Trigger playback as soon as the decode finishes.
        self.audio.autoplay_intent = true;
        vec![]
    }

    /// Entries for the merged Saved picker, tagged by category for `[`/`]`.
    fn saved_picker_entries(&self) -> Vec<(SavedFilter, PickerEntry)> {
        let mut out = Vec::new();
        if let Some(bookmarks) = self.bookmarks.value() {
            for bookmark in bookmarks {
                out.push((
                    SavedFilter::Bookmarks,
                    PickerEntry::new(
                        bookmark.title.clone(),
                        "",
                        PickerAction::OpenArticle(bookmark.title.clone()),
                    )
                    .local(true),
                ));
            }
        }
        if let Some(lib) = self.library.value() {
            for article in &lib.articles {
                out.push((
                    SavedFilter::Offline,
                    PickerEntry::new(
                        article.title.clone(),
                        "",
                        PickerAction::OpenArticle(article.title.clone()),
                    )
                    .local(true),
                ));
            }
        }
        out
    }

    fn offline_entries(&self) -> Vec<PickerEntry> {
        let mut out = Vec::new();
        if let Some(lib) = self.library.value() {
            for article in &lib.articles {
                out.push(
                    PickerEntry::new(
                        article.title.clone(),
                        "",
                        PickerAction::OpenArticle(article.title.clone()),
                    )
                    .local(true),
                );
            }
        }
        if let Some(home) = self.home.value() {
            out.push(PickerEntry::new(
                format!("Feed · {}", home.date),
                format!("{} items", home.item_count()),
                PickerAction::OpenFeed(home.date),
            ));
        }
        if let Some(bookmarks) = self.bookmarks.value() {
            for bookmark in bookmarks {
                out.push(
                    PickerEntry::new(
                        bookmark.title.clone(),
                        "",
                        PickerAction::OpenArticle(bookmark.title.clone()),
                    )
                    .local(true),
                );
            }
        }
        if let Some(history) = self.history.value() {
            for entry in history {
                out.push(
                    PickerEntry::new(
                        entry.title.clone(),
                        "",
                        PickerAction::OpenArticle(entry.title.clone()),
                    )
                    .local(true),
                );
            }
        }
        if let Some(lists) = self.lists.value() {
            for list in lists {
                out.push(PickerEntry::new(
                    list.name.clone(),
                    format!("{} articles", list.item_count),
                    PickerAction::OpenList(list.id),
                ));
            }
        }
        out
    }

    fn list_entries(&self) -> Vec<PickerEntry> {
        let mut out = Vec::new();
        if let Some(lists) = self.lists.value() {
            for list in lists {
                out.push(PickerEntry::new(
                    list.name.clone(),
                    format!("{} articles", list.item_count),
                    PickerAction::OpenList(list.id),
                ));
            }
        }
        out.push(PickerEntry::new(
            "＋ New reading list",
            "create a local list",
            PickerAction::CreateList,
        ));
        out
    }

    fn theme_entries(&self) -> Vec<PickerEntry> {
        self.themes
            .iter()
            .enumerate()
            .map(|(i, theme)| {
                PickerEntry::new(
                    theme.name.clone(),
                    if theme.light { "light" } else { "dark" },
                    PickerAction::SetTheme(i),
                )
            })
            .collect()
    }

    pub fn apply_picker_entries(&mut self) {
        let mode = self.picker.as_ref().map(|p| p.mode.clone());
        match mode {
            Some(PickerMode::Saved) => {
                let entries = self.saved_picker_entries();
                if let Some(picker) = self.picker.as_mut() {
                    picker.saved_base = entries;
                    picker.apply_saved_filter();
                }
            }
            Some(PickerMode::Lists) | Some(PickerMode::AddToList) => {
                let drilled = self
                    .picker
                    .as_ref()
                    .and_then(|p| p.drilled_list.as_ref().map(|(id, _)| *id));
                if mode == Some(PickerMode::Lists) && drilled.is_some() {
                    // Keep drilled-down entries; they are populated by ListItemsLoaded.
                    return;
                }
                let mut entries = self.list_entries();
                if mode == Some(PickerMode::AddToList) {
                    for entry in &mut entries {
                        if let PickerAction::OpenList(id) = entry.action {
                            entry.action = PickerAction::AddToList(id);
                        }
                    }
                }
                if let Some(picker) = self.picker.as_mut() {
                    picker.drilled_list = None;
                    picker.set_base(entries);
                }
            }
            Some(PickerMode::Theme) => {
                let entries = self.theme_entries();
                if let Some(picker) = self.picker.as_mut() {
                    picker.set_base(entries);
                }
            }
            Some(PickerMode::History) => {
                let entries = self
                    .history
                    .value()
                    .map(|h| {
                        h.iter()
                            .map(|entry| {
                                PickerEntry::new(
                                    entry.title.clone(),
                                    relative_time(entry.visited_at),
                                    PickerAction::OpenArticle(entry.title.clone()),
                                )
                                .local(true)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(picker) = self.picker.as_mut() {
                    picker.set_base(entries);
                }
            }
            _ => {}
        }
    }

    pub fn set_picker_search_results(&mut self, query: &str, hits: Vec<SearchHit>) {
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        if picker.mode != PickerMode::Search || picker.input.text() != query {
            return;
        }
        let mut entries: Vec<PickerEntry> = hits
            .iter()
            .map(|hit| {
                PickerEntry::new(
                    hit.title.clone(),
                    strip_snippet(&hit.snippet),
                    PickerAction::OpenArticle(hit.title.clone()),
                )
                .local(hit.local)
            })
            .collect();
        let local: Vec<PickerEntry> = picker.base.iter().filter(|e| e.local).cloned().collect();
        if !local.is_empty() {
            entries.extend(local.into_iter().take(5));
        }
        if entries.is_empty() && !query.trim().is_empty() {
            entries.push(PickerEntry::new(
                format!("Open “{query}”"),
                "no search results · open the exact title",
                PickerAction::OpenArticle(query.to_string()),
            ));
        }
        picker.loading = false;
        picker.error = None;
        picker.set_base(entries);
    }

    pub fn set_local_search_results(&mut self, query: &str, hits: Vec<SearchHit>) {
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        if picker.mode != PickerMode::Search || picker.input.text() != query {
            return;
        }
        let local: Vec<PickerEntry> = hits
            .iter()
            .map(|hit| {
                PickerEntry::new(
                    hit.title.clone(),
                    format!("󰇚󰥔 · {}", strip_snippet(&hit.snippet)),
                    PickerAction::OpenArticle(hit.title.clone()),
                )
                .local(true)
            })
            .collect();
        if local.is_empty() {
            return;
        }
        let mut merged = local;
        for entry in &picker.base {
            if !entry.local
                && !merged
                    .iter()
                    .any(|e| e.label.eq_ignore_ascii_case(&entry.label))
            {
                merged.push(entry.clone());
            }
        }
        picker.set_base(merged);
    }

    pub fn close_picker(&mut self) {
        // `esc`/`PickerClose` reverts a live theme preview; `enter` clears the
        // revert snapshot first so the chosen palette sticks.
        let previewing = self
            .picker
            .as_ref()
            .map(|picker| picker.mode == PickerMode::Theme)
            .unwrap_or(false);
        if previewing {
            self.revert_picker_theme();
        }
        self.picker = None;
        self.overlay = Overlay::None;
        self.search_due = None;
        self.search_results = Loadable::Idle;
        self.picker_preview = PickerPreview::default();
    }

    pub fn take_pending(&mut self) -> Vec<Cmd> {
        std::mem::take(&mut self.pending_cmds)
    }

    pub fn queue(&mut self, cmd: Cmd) {
        self.pending_cmds.push(cmd);
    }

    pub fn queue_media(&mut self, spec: &MediaSpec) {
        if !self.images_enabled() {
            return;
        }
        let key = spec.key();
        if self.images.contains_key(&key) {
            return;
        }
        self.images.insert(
            key.clone(),
            Loadable::Loading {
                stage: LoadStage::Downloading,
                progress: None,
                started_at: Instant::now(),
                previous: None,
                cancel: tokio_util::sync::CancellationToken::new(),
            },
        );
        match spec.kind {
            MediaKind::Audio => {
                self.audio.key = Some(key.clone());
                self.audio.title = spec.title.clone();
                self.audio.status = crate::media::AudioStatus::Loading;
                self.audio.data = None;
                self.audio.error = None;
                self.audio.position = 0.0;
                self.queue(Cmd::LoadAudio {
                    key,
                    url: spec.url.clone(),
                    title: spec.title.clone(),
                });
            }
            MediaKind::Video => {
                self.video.key = Some(key.clone());
                self.video.title = spec.title.clone();
                self.video.status = crate::media::VideoStatus::Loading;
                self.video.frame = None;
                self.video.position = 0.0;
                self.video.error = None;
                self.queue(Cmd::LoadVideo {
                    key,
                    url: spec.url.clone(),
                    title: spec.title.clone(),
                });
            }
            MediaKind::Document => {}
            _ => self.queue(Cmd::LoadMedia {
                key,
                url: spec.url.clone(),
                kind: spec.kind,
            }),
        }
    }

    pub fn queue_math(&mut self, tex: &str) {
        if tex.trim().is_empty() || !self.config.media.enabled {
            return;
        }
        let key = math_key(tex, self.is_light());
        if self.math_images.contains_key(&key) {
            return;
        }
        self.math_images.insert(
            key.clone(),
            Loadable::Loading {
                stage: LoadStage::Decoding,
                progress: None,
                started_at: Instant::now(),
                previous: None,
                cancel: tokio_util::sync::CancellationToken::new(),
            },
        );
        self.queue(Cmd::RenderMath {
            key,
            tex: tex.to_string(),
            light: self.is_light(),
        });
    }

    pub fn queue_article_assets(&mut self, article: &Article) {
        for spec in article.media.iter().take(24) {
            self.queue_media(spec);
        }
        for tex in article.math().take(32) {
            self.queue_math(tex);
        }
    }

    pub fn ensure_layout(&mut self) {
        let width = self.width.max(24);
        let sidebar_w = if self.screen == Screen::Article && self.show_toc_sidebar && width >= 110 {
            30
        } else {
            0
        };
        let layout_width = width.saturating_sub(sidebar_w);
        let theme = self.theme();
        let light = self.is_light();
        let media_enabled = self.images_enabled();
        let syntax_enabled = self.config.render.syntax_highlight;
        let max_media_height = self.article_view_height.saturating_sub(4).clamp(6, 22);
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if tab.doc_width == layout_width
            && tab.doc_media_enabled == media_enabled
            && tab.doc_max_media_height == max_media_height
        {
            return;
        }
        let Some(article) = tab.article.value() else {
            return;
        };
        let opts = crate::render::layout::LayoutOptions {
            light,
            media_enabled,
            syntax_enabled,
            max_media_height,
        };
        // Hard cap line length for readability.
        let text_width = layout_width.saturating_sub(6).clamp(24, 96);
        let doc = build_document(article, text_width, theme, opts);
        tab.doc_width = layout_width;
        tab.doc_media_enabled = media_enabled;
        tab.doc_max_media_height = max_media_height;
        tab.doc = Some(doc);
        self.sync_article_link_cursor();
    }

    pub fn article_total_height(&self) -> u16 {
        self.active_tab()
            .and_then(|t| t.doc.as_ref())
            .map(|d| d.lines.len() as u16)
            .unwrap_or(0)
    }

    pub fn scroll_article(&mut self, delta: i32) {
        let total = self.article_total_height() as i32;
        let view = self.article_view_height.max(1) as i32;
        let max = (total - view + 4).max(0);
        if let Some(tab) = self.active_tab_mut() {
            tab.scroll = (tab.scroll as i32 + delta).clamp(0, max) as u16;
        }
        self.sync_article_link_cursor();
        self.reset_auto_peek();
    }

    pub fn move_article_cursor(&mut self, delta: i32) {
        let total = self.article_total_height() as usize;
        if total == 0 {
            return;
        }
        let view = self.article_view_height.max(1) as usize;
        let max_scroll = total.saturating_sub(view.saturating_sub(2)) as i32;
        if let Some(tab) = self.active_tab_mut() {
            let next = (tab.cursor_line as i32 + delta).clamp(0, total.saturating_sub(1) as i32);
            tab.cursor_line = next as usize;
            // Keep cursor visible in the viewport.
            if tab.cursor_line < tab.scroll as usize {
                tab.scroll = tab.cursor_line as u16;
            } else if tab.cursor_line >= tab.scroll as usize + view.saturating_sub(1) {
                tab.scroll = tab.cursor_line.saturating_sub(view.saturating_sub(2)) as u16;
            }
            let max_s = (total.saturating_sub(view.saturating_sub(4))) as u16;
            if tab.scroll > max_s {
                tab.scroll = max_s;
            }
        }
        let _ = max_scroll;
        self.sync_article_link_cursor();
        self.reset_auto_peek();
    }

    pub fn jump_related_article(&mut self) -> Vec<Cmd> {
        let Some(tab) = self.active_tab() else {
            return vec![];
        };
        let Some(doc) = tab.doc.as_ref() else {
            return vec![];
        };
        let current = tab.title.to_lowercase();
        let target = doc.links.iter().find_map(|l| {
            if l.target.kind == LinkKind::Article && l.target.label.to_lowercase() != current {
                Some(l.target.clone())
            } else {
                None
            }
        });
        if let Some(target) = target {
            return self.open_article(target.target, false);
        }
        self.toast("no related article found", true);
        vec![]
    }

    pub fn sync_article_link_cursor(&mut self) {
        let idx = self.active_tab().and_then(|tab| {
            let line = tab.cursor_line;
            tab.doc
                .as_ref()
                .and_then(|doc| doc.links.iter().position(|l| l.line == line))
        });
        self.link_cursor = idx;
    }

    pub fn jump_link_in_line(&mut self, forward: bool) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let Some(doc) = tab.doc.as_ref() else {
            return;
        };
        let line = tab.cursor_line;
        let indices: Vec<usize> = doc
            .links
            .iter()
            .enumerate()
            .filter_map(|(i, l)| if l.line == line { Some(i) } else { None })
            .collect();
        if indices.is_empty() {
            self.toast("no links on this line", true);
            return;
        }
        let current = self.link_cursor.filter(|i| indices.contains(i));
        let pos = current
            .and_then(|c| indices.iter().position(|&i| i == c))
            .unwrap_or(0);
        let next_pos = if forward {
            (pos + 1) % indices.len()
        } else {
            (pos + indices.len() - 1) % indices.len()
        };
        self.link_cursor = Some(indices[next_pos]);
    }

    pub fn toggle_article_visual(&mut self) {
        if let Some(tab) = self.active_tab_mut() {
            if tab.visual_anchor.is_some() {
                tab.visual_anchor = None;
            } else {
                tab.visual_anchor = Some(tab.cursor_line);
            }
        }
    }

    pub fn toggle_zen_mode(&mut self) {
        self.zen_mode = !self.zen_mode;
        if self.zen_mode {
            self.picker = None;
            self.overlay = Overlay::None;
            self.toast("zen mode on", false);
        } else {
            self.toast("zen mode off", false);
        }
    }

    pub fn clear_article_visual(&mut self) {
        if let Some(tab) = self.active_tab_mut() {
            tab.visual_anchor = None;
        }
    }

    pub fn yank_article_selection_text(&self) -> Option<String> {
        let tab = self.active_tab()?;
        let doc = tab.doc.as_ref()?;
        let (start, end) = if let Some(anchor) = tab.visual_anchor {
            let a = anchor.min(tab.cursor_line);
            let b = anchor.max(tab.cursor_line);
            (a, b)
        } else {
            (tab.cursor_line, tab.cursor_line)
        };
        let mut out = String::new();
        for (i, line) in doc.lines.iter().enumerate().take(end + 1).skip(start) {
            let _ = i;
            let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            out.push_str(text.trim_end());
            out.push('\n');
        }
        if out.is_empty() { None } else { Some(out) }
    }

    #[allow(dead_code)]
    pub fn article_selection_range(&self) -> Option<(usize, usize)> {
        let tab = self.active_tab()?;
        let anchor = tab.visual_anchor?;
        Some((anchor.min(tab.cursor_line), anchor.max(tab.cursor_line)))
    }

    pub fn scroll_to_article_line(&mut self, line: u16) {
        let line_usize = line as usize;
        if let Some(tab) = self.active_tab_mut() {
            tab.scroll = line.saturating_sub(2);
            tab.cursor_line = line_usize;
        }
        self.sync_article_link_cursor();
        self.reset_auto_peek();
    }

    /// Open the floating in-page search bar on the current article.
    pub fn open_find_picker(&mut self) -> Vec<Cmd> {
        if self.screen != Screen::Article {
            return vec![];
        }
        if self.active_tab().is_none_or(|tab| tab.doc.is_none()) {
            self.toast("article is still laying out", true);
            return vec![];
        }
        let mut picker = Picker::new(PickerMode::FindInArticle);
        picker.set_base(Vec::new());
        self.picker = Some(picker);
        self.finder = None;
        self.overlay = Overlay::None;
        vec![]
    }

    fn find_picker_entries(&self, query: &str) -> Vec<PickerEntry> {
        let Some(doc) = self.active_tab().and_then(|tab| tab.doc.as_ref()) else {
            return vec![];
        };
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return vec![];
        }
        let q_chars: Vec<char> = q.chars().collect();
        let mut entries = Vec::new();
        for (index, line) in doc.lines.iter().enumerate() {
            let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            let lower = text.to_lowercase();
            let chars: Vec<char> = lower.chars().collect();
            if chars.len() < q_chars.len()
                || !chars
                    .windows(q_chars.len())
                    .any(|w| w == q_chars.as_slice())
            {
                continue;
            }
            let snippet = text.trim().replace('\t', " ");
            if snippet.is_empty() {
                continue;
            }
            entries.push(PickerEntry::new(
                snippet,
                format!("line {}", index + 1),
                PickerAction::ScrollToLine(index as u16),
            ));
            if entries.len() >= 300 {
                break;
            }
        }
        entries
    }

    pub fn close_finder(&mut self) {
        self.finder = None;
    }

    /// Recompute the matched line indices from the current query.
    pub fn refresh_finder_matches(&mut self) {
        let Some(finder) = self.finder.as_ref() else {
            return;
        };
        let query = finder.input.text().to_lowercase();
        if query.is_empty() {
            if let Some(finder) = self.finder.as_mut() {
                finder.matches.clear();
                finder.current = 0;
            }
            return;
        }
        let query_chars: Vec<char> = query.chars().collect();
        let matches = {
            let Some(doc) = self.active_tab().and_then(|tab| tab.doc.as_ref()) else {
                return;
            };
            let mut matches = Vec::new();
            for (index, line) in doc.lines.iter().enumerate() {
                let text: String = line
                    .spans
                    .iter()
                    .flat_map(|span| span.content.chars())
                    .collect::<String>()
                    .to_lowercase();
                let chars: Vec<char> = text.chars().collect();
                if chars.len() >= query_chars.len()
                    && chars
                        .windows(query_chars.len())
                        .any(|window| window == query_chars.as_slice())
                {
                    matches.push(index);
                }
            }
            matches
        };
        if let Some(finder) = self.finder.as_mut() {
            finder.matches = matches;
            finder.current = finder.current.min(finder.matches.len().saturating_sub(1));
        }
    }

    /// Jump the article view to the highlighted match.
    pub fn finder_reveal(&mut self) {
        let Some(finder) = &self.finder else {
            return;
        };
        let Some(&line) = finder.matches.get(finder.current) else {
            return;
        };
        let view = self.article_view_height.max(1) as usize;
        if let Some(tab) = self.active_tab_mut() {
            let top = tab.scroll as usize;
            if line < top + 1 {
                tab.scroll = line.saturating_sub(1) as u16;
            } else if line >= top + view.saturating_sub(1) {
                tab.scroll = (line + 2).saturating_sub(view) as u16;
            }
        }
    }

    pub fn finder_step(&mut self, delta: i32) {
        let next = {
            let Some(finder) = self.finder.as_mut() else {
                return;
            };
            if finder.matches.is_empty() {
                return;
            }
            let len = finder.matches.len() as i32;
            (finder.current as i32 + delta).rem_euclid(len) as usize
        };
        if let Some(finder) = self.finder.as_mut() {
            finder.current = next;
        }
        self.finder_reveal();
    }

    pub fn handle_finder_key(
        &mut self,
        code: crossterm::event::KeyCode,
        modifiers: crossterm::event::KeyModifiers,
    ) -> Vec<Cmd> {
        use crossterm::event::KeyCode;
        let ctrl = modifiers.contains(crossterm::event::KeyModifiers::CONTROL);
        match code {
            KeyCode::Esc => {
                self.close_finder();
                vec![]
            }
            KeyCode::Enter => {
                self.finder_step(
                    if modifiers.contains(crossterm::event::KeyModifiers::SHIFT) {
                        -1
                    } else {
                        1
                    },
                );
                vec![]
            }
            KeyCode::Down | KeyCode::F(3) => {
                self.finder_step(1);
                vec![]
            }
            KeyCode::Up | KeyCode::BackTab => {
                self.finder_step(-1);
                vec![]
            }
            KeyCode::Backspace => {
                if let Some(finder) = self.finder.as_mut() {
                    finder.input.backspace();
                }
                self.refresh_finder_matches();
                self.finder_reveal();
                vec![]
            }
            KeyCode::Delete => {
                if let Some(finder) = self.finder.as_mut() {
                    finder.input.delete();
                }
                self.refresh_finder_matches();
                vec![]
            }
            KeyCode::Left => {
                if let Some(finder) = self.finder.as_mut() {
                    finder.input.left();
                }
                vec![]
            }
            KeyCode::Right => {
                if let Some(finder) = self.finder.as_mut() {
                    finder.input.right();
                }
                vec![]
            }
            KeyCode::Home => {
                if let Some(finder) = self.finder.as_mut() {
                    finder.input.home();
                }
                vec![]
            }
            KeyCode::End => {
                if let Some(finder) = self.finder.as_mut() {
                    finder.input.end();
                }
                vec![]
            }
            KeyCode::Char('u') if ctrl => {
                if let Some(finder) = self.finder.as_mut() {
                    finder.input.clear();
                }
                self.refresh_finder_matches();
                vec![]
            }
            KeyCode::Char(c) if !ctrl => {
                if let Some(finder) = self.finder.as_mut() {
                    finder.input.insert(c);
                }
                self.refresh_finder_matches();
                self.finder_reveal();
                vec![]
            }
            _ => vec![],
        }
    }

    /// Currently highlighted/focused article link from the keyboard cursor.
    pub fn current_cursor_link_target(&self) -> Option<LinkTarget> {
        let idx = self.link_cursor?;
        let tab = self.active_tab()?;
        let doc = tab.doc.as_ref()?;
        doc.links.get(idx).map(|l| l.target.clone())
    }

    /// Snapshot the link to peek at with Ctrl+K: the cursor-highlighted link,
    /// then hovered link, else the first link visible in the current viewport.
    pub fn cursor_link_target(&self) -> Option<LinkTarget> {
        if let Some(target) = self.current_cursor_link_target()
            && target.kind != LinkKind::Citation
        {
            return Some(target);
        }
        if let Some(hover) = &self.hover
            && hover.target.kind != LinkKind::Citation
        {
            return Some(hover.target.clone());
        }
        let tab = self.active_tab()?;
        let doc = tab.doc.as_ref()?;
        let top = tab.scroll as usize;
        let bottom = top + self.article_view_height.max(1) as usize;
        doc.links
            .iter()
            .find(|link| link.line >= top && link.line < bottom)
            .map(|link| link.target.clone())
    }

    /// Jump to the next/previous article link (Alt+J/Alt+K).
    pub fn jump_link(&mut self, forward: bool) -> Vec<Cmd> {
        if !self.config.keys.link_jump {
            self.toast("link jumping is disabled (config [keys].link_jump)", true);
            return vec![];
        }
        let (len, top, next_line, next_target) = {
            let Some(tab) = self.active_tab() else {
                return vec![];
            };
            let Some(doc) = tab.doc.as_ref() else {
                self.toast("article is still loading", true);
                return vec![];
            };
            if doc.links.is_empty() {
                self.toast("no links in this article", true);
                return vec![];
            }
            let len = doc.links.len();
            let top = tab.scroll as usize;
            let current = self.link_cursor.filter(|&i| i < len);
            let next = match (current, forward) {
                (Some(i), true) => (i + 1) % len,
                (Some(i), false) => (i + len - 1) % len,
                (None, true) => doc.links.iter().position(|l| l.line >= top).unwrap_or(0),
                (None, false) => doc
                    .links
                    .iter()
                    .rposition(|l| l.line <= top + 1)
                    .unwrap_or(len.saturating_sub(1)),
            };
            (
                len,
                top,
                doc.links[next].line as u16,
                doc.links[next].target.clone(),
            )
        };
        let _ = (len, top);
        self.link_cursor = Some(
            self.active_tab()
                .and_then(|t| t.doc.as_ref())
                .and_then(|d| d.links.iter().position(|l| l.target == next_target))
                .unwrap_or(0),
        );
        let view = self.article_view_height.saturating_sub(2).max(1);
        let target_scroll = next_line.saturating_sub(view / 3);
        if let Some(tab) = self.active_tab_mut() {
            tab.scroll = target_scroll;
            tab.cursor_line = next_line as usize;
        }
        self.sync_article_link_cursor();
        self.reset_auto_peek();
        if self.config.keys.peek_on_jump {
            return self.peek_target(next_target);
        }
        vec![]
    }

    pub fn reset_auto_peek(&mut self) {
        self.auto_peek_focus_target = None;
        self.auto_peek_focus_since = Instant::now();
        self.auto_peek_focus_done = false;
    }

    fn peek_target(&mut self, target: LinkTarget) -> Vec<Cmd> {
        self.peek = PeekState {
            title: target.label.clone(),
            target: Some(target.clone()),
            summary: None,
            image: None,
            req: None,
            error: None,
            loading: false,
            scroll: 0,
        };
        self.overlay = Overlay::Peek;
        if target.kind == LinkKind::Article {
            let req = RequestId::new();
            self.peek.req = Some(req);
            self.peek.loading = true;
            self.start_activity(
                req,
                ActivityKind::FetchArticle,
                format!("peek {}", target.target),
                SurfaceId::Article,
                true,
            );
            return vec![Cmd::LoadPeek {
                req,
                title: target.target,
            }];
        }
        vec![]
    }

    /// Open the peek overlay for the currently highlighted cursor link and
    /// kick off a summary fetch (article links only).
    pub fn peek_cursor_link(&mut self) -> Vec<Cmd> {
        let Some(target) = self
            .current_cursor_link_target()
            .or_else(|| self.cursor_link_target())
        else {
            self.toast("no highlighted link to peek", true);
            return vec![];
        };
        self.peek_target(target)
    }

    pub fn toggle_bookmark_current(&mut self) -> Vec<Cmd> {
        let Some(tab) = self.active_tab() else {
            return vec![];
        };
        let title = tab.title.clone();
        vec![Cmd::ToggleBookmark { title }]
    }

    pub fn add_current_to_list(&mut self) -> Vec<Cmd> {
        let Some(tab) = self.active_tab() else {
            self.toast("open an article to add it to a reading list", true);
            return vec![];
        };
        let title = tab.title.clone();
        if title.is_empty() {
            return vec![];
        }
        self.open_add_to_list(title)
    }

    pub fn highlighted_link_article_title(&self) -> Option<String> {
        if self.config.keys.link_jump
            && let Some(idx) = self.link_cursor
            && let Some(target) = self
                .active_tab()
                .and_then(|t| t.doc.as_ref())
                .and_then(|d| d.links.get(idx))
                .map(|l| l.target.clone())
            && target.kind == LinkKind::Article
        {
            return Some(target.target);
        }
        let target = self.cursor_link_target()?;
        if target.kind == LinkKind::Article {
            Some(target.target)
        } else {
            None
        }
    }

    pub fn add_highlighted_link_to_list(&mut self) -> Vec<Cmd> {
        let Some(title) = self.highlighted_link_article_title() else {
            self.toast("no highlighted article link to add", true);
            return vec![];
        };
        self.open_add_to_list(title)
    }

    pub fn next_theme(&mut self) -> Vec<Cmd> {
        if self.themes.is_empty() {
            return vec![];
        }
        self.theme_idx = (self.theme_idx + 1) % self.themes.len();
        self.persist_theme();
        self.invalidate_layout();
        vec![]
    }

    pub fn prev_theme(&mut self) -> Vec<Cmd> {
        if self.themes.is_empty() {
            return vec![];
        }
        self.theme_idx = self
            .theme_idx
            .checked_sub(1)
            .unwrap_or(self.themes.len() - 1);
        self.persist_theme();
        self.invalidate_layout();
        vec![]
    }

    pub fn set_theme(&mut self, idx: usize) -> Vec<Cmd> {
        if idx < self.themes.len() {
            self.theme_idx = idx;
            self.persist_theme();
            self.invalidate_layout();
            self.toast(format!("theme · {}", self.themes[idx].name), false);
        }
        vec![]
    }

    fn persist_theme(&mut self) {
        let name = self.current_theme().name.clone();
        if self.last_saved_theme.as_deref() == Some(name.as_str()) {
            return;
        }
        self.config.theme.name = name.clone();
        let _ = self.config.save();
        self.last_saved_theme = Some(name);
    }

    pub fn invalidate_layout(&mut self) {
        for tab in &mut self.tabs {
            tab.doc_width = 0;
        }
    }

    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(Toast {
            text: text.into(),
            error,
            created: Instant::now(),
        });
    }

    pub fn handle_msg(&mut self, msg: Msg) -> Vec<Cmd> {
        match msg {
            Msg::Tick => self.tick(),
            Msg::Resize(w, h) => {
                self.width = w;
                self.height = h;
                self.invalidate_layout();
                vec![]
            }
            Msg::Quit => {
                self.should_quit = true;
                vec![]
            }
            Msg::FeedLoaded { req, date, result } => {
                if req != self.feed_req || date != self.feed_date {
                    return vec![];
                }
                self.finish_activity(req);
                match result {
                    Ok(feed) => {
                        self.update_trending_pool(&feed, date);
                        let source = feed.source;
                        let featured = feed
                            .sections
                            .iter()
                            .position(|s| s.kind == crate::core::FeedKind::FeaturedArticle)
                            .unwrap_or(0);
                        tracing::debug!(
                            date = %date,
                            sections = feed.sections.len(),
                            trending_pool = self.trending_pool.len(),
                            source = ?source,
                            "feed loaded"
                        );
                        self.home = Loadable::ready(feed, source);
                        self.feed_section = featured;
                        self.feed_item = 0;
                        self.feed_scroll = 0;
                        self.queue_feed_thumbnails();
                        self.toast(format!("feed · {date}"), false);
                    }
                    Err(err) => {
                        if let Some(cached) = self.home.value_arc() {
                            self.update_trending_pool(&cached, date);
                            tracing::debug!(
                                date = %date,
                                trending_pool = self.trending_pool.len(),
                                error = %err.message,
                                "feed load failed; kept cached feed"
                            );
                            self.home = Loadable::failed_with(err.clone(), Some(cached));
                        } else {
                            tracing::debug!(date = %date, error = %err.message, "feed load failed");
                            self.home = Loadable::failed(err.clone());
                        }
                        if err.kind != crate::core::LoadErrorKind::Cancelled {
                            self.toast(err.message.clone(), true);
                        }
                    }
                }
                vec![]
            }
            Msg::ArticleLoaded { req, tab, result } => {
                self.finish_activity(req);
                let Some(target) = self.tabs.iter_mut().find(|t| t.id == tab) else {
                    return vec![];
                };
                if target.request != req {
                    return vec![];
                }
                match result {
                    Ok(article) => {
                        let source = article.source;
                        target.title = article.display_title.clone();
                        target.summary = article.summary.clone();
                        target.media = article.media.clone();
                        target.article = Loadable::ready(article.clone(), source);
                        if let Some((scroll, cursor)) = target.pending_restore.take() {
                            target.scroll = scroll;
                            target.cursor_line = cursor;
                        } else {
                            target.scroll = 0;
                            target.cursor_line = 0;
                        }
                        target.doc = None;
                        target.doc_width = 0;
                        if self.active_tab == Some(tab) {
                            self.screen = Screen::Article;
                            self.overlay = Overlay::None;
                        }
                        self.queue_article_assets(&article);
                        self.toast(format!("opened · {}", article.title), false);
                        let mut cmds = self.take_pending();
                        cmds.push(Cmd::LoadBookmarkState {
                            title: article.title.clone(),
                        });
                        cmds
                    }
                    Err(err) => {
                        let previous = target.article.value_arc();
                        target.article = if let Some(prev) = previous {
                            Loadable::failed_with(err.clone(), Some(prev))
                        } else {
                            Loadable::failed(err.clone())
                        };
                        if err.kind != crate::core::LoadErrorKind::Cancelled {
                            self.toast(err.message, true);
                        }
                        vec![]
                    }
                }
            }
            Msg::SearchResults { req, query, result } => {
                if let Some(picker) = self.picker.as_ref()
                    && picker.online_req == Some(req)
                {
                    self.finish_activity(req);
                    match result {
                        Ok(hits) => self.set_picker_search_results(&query, hits),
                        Err(err) => {
                            if let Some(picker) = self.picker.as_mut() {
                                picker.loading = false;
                                picker.error = Some(err.message);
                            }
                        }
                    }
                }
                vec![]
            }
            Msg::LocalSearchResults { query, result } => {
                if let Ok(hits) = result {
                    self.set_local_search_results(&query, hits);
                }
                vec![]
            }
            Msg::BookmarksLoaded(result) => {
                match result {
                    Ok(items) => {
                        self.bookmarks = Loadable::ready(items, Source::Local);
                        self.bookmark_index = self.bookmark_index.min(
                            self.bookmarks
                                .value()
                                .map(|b| b.len())
                                .unwrap_or(0)
                                .saturating_sub(1),
                        );
                    }
                    Err(err) => {
                        self.bookmarks = Loadable::failed(err.clone());
                        self.toast(err.message, true);
                    }
                }
                self.apply_picker_entries();
                vec![]
            }
            Msg::HistoryLoaded(result) => {
                match result {
                    Ok(items) => {
                        self.history = Loadable::ready(items, Source::Local);
                        self.history_index = self.history_index.min(
                            self.history
                                .value()
                                .map(|h| h.len())
                                .unwrap_or(0)
                                .saturating_sub(1),
                        );
                    }
                    Err(err) => {
                        self.history = Loadable::failed(err.clone());
                        self.toast(err.message, true);
                    }
                }
                self.apply_picker_entries();
                vec![]
            }
            Msg::ListsLoaded(result) => {
                match result {
                    Ok(items) => {
                        self.lists = Loadable::ready(items, Source::Local);
                        self.list_index = self.list_index.min(
                            self.lists
                                .value()
                                .map(|l| l.len())
                                .unwrap_or(0)
                                .saturating_sub(1),
                        );
                    }
                    Err(err) => {
                        self.lists = Loadable::failed(err.clone());
                        self.toast(err.message, true);
                    }
                }
                self.apply_picker_entries();
                vec![]
            }
            Msg::LibraryLoaded(result) => {
                match result {
                    Ok(lib) => {
                        self.library = Loadable::ready(lib, Source::Local);
                        self.apply_picker_entries();
                    }
                    Err(err) => {
                        self.library = Loadable::failed(err.clone());
                    }
                }
                vec![]
            }
            Msg::ListItemsLoaded { list_id, result } => {
                let picker_drilled = self.picker.as_ref().is_some_and(|p| {
                    p.mode == PickerMode::Lists
                        && p.drilled_list.as_ref().map(|(id, _)| *id) == Some(list_id)
                });

                if self.active_list == Some(list_id) {
                    match &result {
                        Ok(items) => {
                            self.list_items = Loadable::ready(items.clone(), Source::Local);
                            self.list_item_index = self.list_item_index.min(
                                self.list_items
                                    .value()
                                    .map(|l| l.len())
                                    .unwrap_or(0)
                                    .saturating_sub(1),
                            );
                        }
                        Err(err) => {
                            self.list_items = Loadable::failed(err.clone());
                            if !picker_drilled {
                                self.toast(err.message.clone(), true);
                            }
                        }
                    }
                }

                if picker_drilled {
                    match result {
                        Ok(items) => {
                            let entries = if items.is_empty() {
                                vec![PickerEntry::new(
                                    "No articles in this list",
                                    "open an article and add it with a",
                                    PickerAction::OpenList(list_id),
                                )]
                            } else {
                                items
                                    .into_iter()
                                    .map(|title| {
                                        PickerEntry::new(
                                            title.clone(),
                                            "open article",
                                            PickerAction::OpenArticle(title),
                                        )
                                    })
                                    .collect::<Vec<_>>()
                            };
                            if let Some(picker) = self.picker.as_mut() {
                                picker.loading = false;
                                picker.error = None;
                                picker.set_base(entries);
                            }
                        }
                        Err(err) => {
                            if let Some(picker) = self.picker.as_mut() {
                                picker.loading = false;
                                picker.error = Some(err.message.clone());
                            }
                            self.toast(err.message, true);
                        }
                    }
                }
                vec![]
            }
            Msg::ListPreviewLoaded { list_id, result } => {
                if self.list_picker_preview.list_id != Some(list_id) {
                    return vec![];
                }
                match result {
                    Ok(items) => {
                        for (_, thumb) in &items {
                            if let Some(url) = thumb {
                                self.queue_media(&crate::core::MediaSpec::new(
                                    url.clone(),
                                    crate::core::MediaKind::Image,
                                ));
                            }
                        }
                        self.list_picker_preview.items = Loadable::ready(items, Source::Local);
                    }
                    Err(err) => {
                        self.list_picker_preview.items = Loadable::failed(err);
                    }
                }
                self.take_pending()
            }
            Msg::ListCreated(result) => match result {
                Ok(list) => {
                    self.toast(format!("created · {}", list.name), false);
                    let mut cmds = vec![Cmd::LoadLists, Cmd::LoadLibrary];
                    if let Some(title) = self.pending_list_add.take() {
                        cmds.push(Cmd::AddToList {
                            list_id: list.id,
                            title,
                        });
                    }
                    cmds
                }
                Err(err) => {
                    self.toast(err.message, true);
                    vec![]
                }
            },
            Msg::ListDeleted { list_id, result } => {
                if let Err(err) = result {
                    self.toast(err.message, true);
                } else {
                    if self.active_list == Some(list_id) {
                        self.active_list = None;
                        self.screen = Screen::Lists;
                    }
                    self.toast("reading list deleted", false);
                }
                self.confirm_list = None;
                vec![Cmd::LoadLists, Cmd::LoadLibrary]
            }
            Msg::ArticleAddedToList {
                list_id,
                title,
                added,
                result,
            } => {
                if let Err(err) = result {
                    self.toast(err.message, true);
                } else if added {
                    self.toast(format!("saved “{title}”"), false);
                    let _ = list_id;
                } else {
                    self.toast(format!("already in reading list · “{title}”"), true);
                    let _ = list_id;
                }
                self.pending_list_add = None;
                // Keep picker open for drill-down list browsing in Lists mode; close for add flow.
                if !self
                    .picker
                    .as_ref()
                    .is_some_and(|p| matches!(p.mode, PickerMode::Lists))
                {
                    self.picker = None;
                }
                vec![Cmd::LoadLists, Cmd::LoadLibrary]
            }
            Msg::ArticleRemovedFromList { result, .. } => {
                if let Err(err) = result {
                    self.toast(err.message, true);
                } else {
                    self.toast("removed from reading list", false);
                }
                if let Some(list_id) = self.active_list {
                    vec![Cmd::LoadListItems { list_id }, Cmd::LoadLists]
                } else {
                    vec![Cmd::LoadLists]
                }
            }
            Msg::BookmarkStateLoaded { title, bookmarked } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.title == title) {
                    tab.bookmarked = bookmarked;
                }
                vec![]
            }
            Msg::PeekLoaded {
                req,
                title,
                summary,
                image,
                error,
            } => {
                self.finish_activity(req);
                // Route the result to whichever peek it belongs to.
                if self.picker_preview.req == Some(req) {
                    self.picker_preview.summary = Some(summary);
                    self.picker_preview.image = image;
                    self.picker_preview.error = error;
                    self.picker_preview.loading = false;
                    self.picker_preview.title = title;
                    if let Some(url) = self.picker_preview.image.clone() {
                        self.queue_media(&MediaSpec::new(url, MediaKind::Image));
                    }
                } else if self.peek.req == Some(req) {
                    self.peek.summary = Some(summary);
                    self.peek.image = image;
                    self.peek.error = error;
                    self.peek.loading = false;
                    self.peek.title = title;
                    if let Some(url) = self.peek.image.clone() {
                        self.queue_media(&MediaSpec::new(url, MediaKind::Image));
                    }
                }
                vec![]
            }
            Msg::BookmarkToggled {
                title,
                bookmarked,
                result,
            } => {
                if let Err(err) = result {
                    self.toast(err.message, true);
                } else {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.title == title) {
                        tab.bookmarked = bookmarked;
                    }
                    self.toast(
                        if bookmarked {
                            format!("saved · {title}")
                        } else {
                            format!("removed · {title}")
                        },
                        false,
                    );
                }
                vec![Cmd::LoadBookmarks, Cmd::LoadLibrary]
            }
            Msg::CachePurged(result) => {
                match result {
                    Ok(bytes) => {
                        self.toast(format!("cache purged · {}", bytes_label(bytes)), false)
                    }
                    Err(err) => self.toast(err.message, true),
                }
                vec![Cmd::LoadLibrary, Cmd::LoadBookmarks, Cmd::LoadHistory]
            }
            Msg::MediaLoaded { key, result } | Msg::MathRendered { key, result } => {
                if let Err(err) = &result {
                    self.toast(format!("media · {}", err.message), true);
                }
                if key.starts_with("math:") {
                    self.math_images.insert(key, loadable_from_result(result));
                } else {
                    self.images.insert(key, loadable_from_result(result));
                }
                vec![]
            }
            Msg::AudioLoaded { key, result } => {
                match result {
                    Ok(data) => {
                        let autoplay = self.config.media.autoplay || self.audio.autoplay_intent;
                        self.audio = AudioState::ready(key, data, autoplay);
                        self.audio.autoplay_intent = false;
                        if autoplay {
                            self.toast("audio · playing", false);
                        } else {
                            self.toast("audio · space to play", false);
                        }
                    }
                    Err(err) => {
                        self.audio.error = Some(err.message.clone());
                        self.toast(format!("audio · {}", err.message), true);
                    }
                }
                vec![]
            }
            Msg::VideoFrame {
                key,
                index,
                total,
                frame,
                position,
            } => {
                self.video.set_frame(key, index, total, frame, position);
                vec![]
            }
            Msg::VideoLoaded {
                key,
                total,
                duration,
            } => {
                self.video.ready(key, total, duration);
                self.toast("video · space to play", false);
                vec![]
            }
            Msg::VideoFailed { key, error } => {
                self.video.fail(key, error.message.clone());
                self.toast(format!("video · {}", error.message), true);
                vec![]
            }
            Msg::VideoStateChanged {
                key,
                playing,
                position,
                volume,
            } => {
                self.video.apply_state(&key, playing, position, volume);
                vec![]
            }
            Msg::Toast { text, error } => {
                self.toast(text, error);
                vec![]
            }
            Msg::OpenUrlResult { url, result } => {
                match result {
                    Ok(()) => self.toast(format!("opened {url}"), false),
                    Err(err) => self.toast(format!("open · {}", err.message), true),
                }
                vec![]
            }
            Msg::ClipboardCopied { ok } => {
                if ok {
                    self.toast("yanked selection", false);
                } else {
                    self.toast("could not copy to clipboard", true);
                }
                vec![]
            }
            Msg::ArticlesCached {
                requested,
                cached,
                failed,
            } => {
                if requested == 0 {
                    self.toast("no articles to save for offline reading", true);
                } else if failed == 0 {
                    self.toast(
                        format!("saved {cached} article(s) for offline reading"),
                        false,
                    );
                } else {
                    self.toast(
                        format!(
                            "saved {cached}/{requested} article(s) for offline reading ({failed} failed)"
                        ),
                        failed == requested,
                    );
                }
                vec![]
            }
        }
    }

    fn tick(&mut self) -> Vec<Cmd> {
        self.tick = self.tick.wrapping_add(1);
        self.prune_stale_activity();
        if let Some(toast) = &self.toast
            && toast.expired()
        {
            self.toast = None;
        }

        let mut cmds = Vec::new();

        // Auto-show peek for the currently highlighted cursor link only.
        // This avoids erratic peeks from stale hover/focus state.
        if self.config.keys.peek_on_hover
            && self.config.keys.peek_hover_ms > 0
            && self.picker.is_none()
            && matches!(self.overlay, Overlay::None)
            && self.screen == Screen::Article
        {
            let candidate = self
                .current_cursor_link_target()
                .filter(|t| t.kind != crate::core::LinkKind::Citation);

            if self.auto_peek_focus_target.as_ref() != candidate.as_ref() {
                self.auto_peek_focus_target = candidate.clone();
                self.auto_peek_focus_since = Instant::now();
                self.auto_peek_focus_done = false;
            }

            if !self.auto_peek_focus_done
                && let Some(target) = self.auto_peek_focus_target.clone()
                && self.auto_peek_focus_since.elapsed()
                    >= Duration::from_millis(self.config.keys.peek_hover_ms)
            {
                self.auto_peek_focus_done = true;
                cmds.extend(self.peek_target(target));
            }
        } else if self.auto_peek_focus_target.is_some() {
            self.auto_peek_focus_target = None;
            self.auto_peek_focus_done = false;
        }

        if let Some(due) = self.search_due
            && Instant::now() >= due
        {
            self.search_due = None;
            if let Some(picker) = self.picker.as_ref()
                && picker.mode == PickerMode::Search
            {
                let query = picker.input.text();
                if query.trim().len() >= 2 {
                    let req = RequestId::new();
                    if let Some(picker) = self.picker.as_mut() {
                        picker.online_req = Some(req);
                        picker.loading = true;
                    }
                    self.search_req = req;
                    self.start_activity(
                        req,
                        ActivityKind::Search,
                        query.clone(),
                        SurfaceId::Search,
                        true,
                    );
                    cmds.push(Cmd::Search {
                        req,
                        query: query.clone(),
                    });
                    cmds.push(Cmd::SearchLocal { query });
                }
            }
        }
        self.queue_feed_thumbnails();
        cmds.extend(self.take_pending());
        cmds
    }

    pub fn queue_feed_thumbnails(&mut self) {
        let Some(feed) = self.home.value_arc() else {
            return;
        };
        let mut specs = Vec::new();
        for section in &feed.sections {
            for item in &section.items {
                if specs.len() >= 16 {
                    break;
                }
                if let Some(url) = &item.thumbnail {
                    specs.push(MediaSpec {
                        url: url.clone(),
                        kind: MediaKind::Image,
                        title: item.title.clone(),
                        description: item.extract.clone(),
                        mime: None,
                        poster: None,
                        duration: None,
                    });
                }
            }
        }
        for spec in specs {
            self.queue_media(&spec);
        }
    }

    /// Toggle decoded audio without touching the UI thread. The runtime drains
    /// the request on its next poll and talks to rodio from the event loop.
    pub fn toggle_audio_playback(&mut self) -> Vec<Cmd> {
        if self.audio.data.is_none() {
            return vec![];
        }
        if self.audio.status == crate::media::AudioStatus::Playing {
            self.audio.pause_requested = true;
            self.audio.status = crate::media::AudioStatus::Paused;
        } else {
            self.audio.play_requested = true;
            self.audio.status = crate::media::AudioStatus::Playing;
        }
        vec![]
    }

    pub fn handle_paste(&mut self, text: &str) -> Vec<Cmd> {
        if let Some(picker) = self.picker.as_mut() {
            picker.input.paste(text);
            return self.picker_input_changed();
        }
        if let Some(new_list) = self.new_list.as_mut() {
            new_list.input.paste(text);
        }
        vec![]
    }

    pub fn handle_picker_key(
        &mut self,
        code: crossterm::event::KeyCode,
        modifiers: crossterm::event::KeyModifiers,
    ) -> Vec<Cmd> {
        use crossterm::event::KeyCode;
        let Some(picker) = self.picker.as_mut() else {
            return vec![];
        };
        match code {
            KeyCode::Esc => {
                self.close_picker();
                vec![]
            }
            KeyCode::Char(']') | KeyCode::Right if picker.mode == PickerMode::ArticleElements => {
                picker.cycle_element_filter(true);
                self.refresh_picker_preview()
            }
            KeyCode::Char('[') | KeyCode::Left if picker.mode == PickerMode::ArticleElements => {
                picker.cycle_element_filter(false);
                self.refresh_picker_preview()
            }
            KeyCode::Char(']') | KeyCode::Right if picker.mode == PickerMode::Saved => {
                picker.cycle_saved_filter(true);
                vec![]
            }
            KeyCode::Char('[') | KeyCode::Left if picker.mode == PickerMode::Saved => {
                picker.cycle_saved_filter(false);
                vec![]
            }
            KeyCode::Char('x') if picker.mode == PickerMode::Tabs => {
                let target = picker
                    .selected_entry()
                    .and_then(|entry| match &entry.action {
                        PickerAction::SwitchTab(id) => Some(*id),
                        _ => None,
                    });
                if let Some(id) = target {
                    self.close_tab(id);
                    if self.tabs.is_empty() {
                        self.close_picker();
                    } else {
                        let entries = self.tab_entries();
                        if let Some(picker) = self.picker.as_mut() {
                            picker.set_base(entries);
                        }
                    }
                }
                vec![]
            }
            KeyCode::Char('p') if picker.mode == PickerMode::Tabs => {
                let target = picker
                    .selected_entry()
                    .and_then(|entry| match &entry.action {
                        PickerAction::SwitchTab(id) => Some(*id),
                        _ => None,
                    });
                if let Some(id) = target {
                    self.toggle_tab_pin(id);
                    let entries = self.tab_entries();
                    if let Some(picker) = self.picker.as_mut() {
                        picker.set_base(entries);
                    }
                }
                vec![]
            }
            KeyCode::Up => {
                picker.select_prev();
                self.preview_picker_theme();
                self.refresh_picker_preview()
            }
            KeyCode::Down => {
                picker.select_next();
                self.preview_picker_theme();
                self.refresh_picker_preview()
            }
            KeyCode::Tab => {
                if picker.mode == PickerMode::FindInArticle {
                    picker.select_next();
                    return vec![];
                }
                picker.select_next();
                self.preview_picker_theme();
                self.refresh_picker_preview()
            }
            KeyCode::Char('p') if picker.mode == PickerMode::ArticleElements => {
                self.toggle_outline_audio()
            }
            KeyCode::Enter => {
                let selected = picker.selected_entry().cloned();
                let query = picker.input.text();
                let mode = picker.mode.clone();
                if let Some(entry) = selected {
                    return self.activate_picker_action(entry.action);
                }
                if mode == PickerMode::Search && !query.trim().is_empty() {
                    self.close_picker();
                    return self.open_article(query, true);
                }
                vec![]
            }
            KeyCode::Char('n') if modifiers.contains(crossterm::event::KeyModifiers::CONTROL) => {
                self.start_new_list(None);
                vec![]
            }
            KeyCode::Backspace => {
                let drilled_lists =
                    picker.mode == PickerMode::Lists && picker.drilled_list.is_some();
                if picker.input.text().is_empty() && drilled_lists {
                    if let Some(picker) = self.picker.as_mut() {
                        picker.drilled_list = None;
                        picker.input.clear();
                        picker.loading = false;
                        picker.error = None;
                    }
                    self.apply_picker_entries();
                    return self.refresh_picker_preview();
                }
                picker.input.backspace();
                self.picker_input_changed()
            }
            KeyCode::Delete => {
                picker.input.delete();
                self.picker_input_changed()
            }
            KeyCode::Left => {
                picker.input.left();
                vec![]
            }
            KeyCode::Right => {
                picker.input.right();
                vec![]
            }
            KeyCode::Home => {
                picker.input.home();
                vec![]
            }
            KeyCode::End => {
                picker.input.end();
                vec![]
            }
            KeyCode::Char('u') if modifiers.contains(crossterm::event::KeyModifiers::CONTROL) => {
                picker.input.clear();
                self.picker_input_changed()
            }
            KeyCode::Char('w') if modifiers.contains(crossterm::event::KeyModifiers::CONTROL) => {
                picker.input.delete_word();
                self.picker_input_changed()
            }
            KeyCode::Char(c) if !modifiers.contains(crossterm::event::KeyModifiers::CONTROL) => {
                picker.input.insert(c);
                self.picker_input_changed()
            }
            _ => vec![],
        }
    }

    fn picker_input_changed(&mut self) -> Vec<Cmd> {
        let mode = self.picker.as_ref().map(|p| p.mode.clone());
        if mode == Some(PickerMode::FindInArticle) {
            let query = self
                .picker
                .as_ref()
                .map(|p| p.input.text())
                .unwrap_or_default();
            let entries = self.find_picker_entries(&query);
            if let Some(picker) = self.picker.as_mut() {
                picker.base = entries;
                picker.entries = picker.base.clone();
                picker.selected = 0;
            }
            return vec![];
        }
        if let Some(picker) = self.picker.as_mut() {
            picker.filter();
        }
        if mode == Some(PickerMode::Search) {
            self.search_due = Some(Instant::now() + Duration::from_millis(220));
        } else {
            self.apply_picker_entries();
        }
        vec![]
    }

    fn activate_picker_action(&mut self, action: PickerAction) -> Vec<Cmd> {
        match action {
            PickerAction::OpenArticle(title) => {
                self.close_picker();
                self.open_article(title, true)
            }
            PickerAction::OpenList(id) => {
                let is_lists_picker = self
                    .picker
                    .as_ref()
                    .is_some_and(|p| p.mode == PickerMode::Lists);
                if is_lists_picker {
                    return self.drill_into_list_picker(id);
                }
                self.close_picker();
                self.open_list(id)
            }
            PickerAction::OpenFeed(date) => {
                self.close_picker();
                self.screen = Screen::Home;
                self.load_feed(date, false)
            }
            PickerAction::CreateList => {
                let title = self.pending_list_add.clone();
                self.close_picker();
                self.start_new_list(title);
                vec![]
            }
            PickerAction::AddToList(id) => {
                let Some(title) = self.pending_list_add.take() else {
                    self.close_picker();
                    return vec![];
                };
                self.close_picker();
                vec![Cmd::AddToList { list_id: id, title }]
            }
            PickerAction::SetTheme(idx) => {
                // Commit: clear the revert snapshot so `close_picker` keeps the
                // chosen palette instead of restoring the old one.
                self.theme_revert = None;
                self.close_picker();
                self.set_theme(idx)
            }
            PickerAction::GoTo(screen) => {
                self.close_picker();
                self.set_screen(screen)
            }
            PickerAction::ScrollToLine(line) => {
                self.close_picker();
                self.scroll_to_article_line(line);
                vec![]
            }
            PickerAction::OpenLink(target) => {
                self.close_picker();
                match target.kind {
                    LinkKind::Article => self.open_article(target.target, false),
                    LinkKind::External | LinkKind::Media => {
                        vec![Cmd::OpenUrl { url: target.target }]
                    }
                    LinkKind::Citation => vec![],
                }
            }
            PickerAction::SwitchTab(id) => {
                self.close_picker();
                self.switch_tab(id)
            }
            PickerAction::RunCommand(command) => {
                self.close_picker();
                self.run_command(command)
            }
        }
    }

    /// Execute a command palette entry.
    pub fn run_command(&mut self, command: CommandKind) -> Vec<Cmd> {
        match command {
            CommandKind::Search => self.open_search_picker(),
            CommandKind::Saved => self.open_saved_picker(),
            CommandKind::Home => self.set_screen(Screen::Home),
            CommandKind::History => self.open_history_picker(),
            CommandKind::Lists => self.open_lists_picker(),

            CommandKind::Themes => self.open_theme_picker(),
            CommandKind::Tabs => self.open_tabs_picker(),
            CommandKind::Calendar => {
                self.open_calendar();
                vec![]
            }
            CommandKind::ToggleBookmark => self.toggle_bookmark_current(),
            CommandKind::AddToList => self.add_current_to_list(),
            CommandKind::Refresh => match self.screen {
                Screen::Home => self.load_feed(self.feed_date, true),
                Screen::Article => self.refresh_article(),
                _ => self.set_screen(self.screen),
            },
            CommandKind::OpenBrowser => {
                if let Some(tab) = self.active_tab() {
                    let url = format!(
                        "https://en.wikipedia.org/wiki/{}",
                        percent_encode_title(&tab.title)
                    );
                    vec![Cmd::OpenUrl { url }]
                } else {
                    vec![]
                }
            }
            CommandKind::NextTheme => self.next_theme(),
            CommandKind::PrevTheme => self.prev_theme(),
            CommandKind::PurgeCache => vec![Cmd::PurgeCache],
            CommandKind::SaveOpenTabsOffline => self.save_open_tabs_offline(),
            CommandKind::SavePageLinksOffline => self.save_page_links_offline(),
            CommandKind::Help => {
                self.overlay = Overlay::Help;
                self.help_scroll = 0;
                vec![]
            }
            CommandKind::Toc => {
                if self.active_tab().and_then(|t| t.doc.as_ref()).is_some() {
                    self.overlay = Overlay::Toc;
                    self.toc_index = 0;
                } else {
                    self.toast("table of contents is not ready yet", true);
                }
                vec![]
            }
            CommandKind::Outline => self.open_element_picker(),
            CommandKind::About => {
                self.overlay = Overlay::About;
                self.about_scroll = 0;
                vec![]
            }
            CommandKind::Welcome => {
                self.overlay = Overlay::Welcome;
                self.welcome_scroll = 0;
                vec![]
            }
            CommandKind::ToggleSidebar => {
                self.show_nav_sidebar = !self.show_nav_sidebar;
                self.toast(
                    if self.show_nav_sidebar {
                        "sidebar on"
                    } else {
                        "sidebar off"
                    },
                    false,
                );
                vec![]
            }
            CommandKind::ToggleZen => {
                self.toggle_zen_mode();
                vec![]
            }
            CommandKind::ZenDimUp => {
                self.zen_dim = (self.zen_dim + 0.05).min(1.0);
                self.toast(format!("zen dim {:.0}%", self.zen_dim * 100.0), false);
                vec![]
            }
            CommandKind::ZenDimDown => {
                self.zen_dim = (self.zen_dim - 0.05).max(0.0);
                self.toast(format!("zen dim {:.0}%", self.zen_dim * 100.0), false);
                vec![]
            }
            CommandKind::Quit => {
                self.should_quit = true;
                vec![]
            }
        }
    }

    pub fn start_new_list(&mut self, add_title: Option<String>) {
        self.overlay = Overlay::NewList;
        self.new_list = Some(NewListState {
            input: LineEditor::new(),
            add_title,
        });
        self.picker = None;
    }

    pub fn confirm_delete_list(&mut self, id: i64) {
        self.confirm_list = Some(id);
        self.overlay = Overlay::ConfirmDeleteList;
    }

    pub fn open_list(&mut self, id: i64) -> Vec<Cmd> {
        self.active_list = Some(id);
        self.screen = Screen::ListDetail;
        self.list_items = Loadable::Loading {
            stage: LoadStage::Connecting,
            progress: None,
            started_at: Instant::now(),
            previous: None,
            cancel: tokio_util::sync::CancellationToken::new(),
        };
        vec![Cmd::LoadListItems { list_id: id }]
    }

    pub fn drill_into_list_picker(&mut self, list_id: i64) -> Vec<Cmd> {
        let name = self
            .lists
            .value()
            .and_then(|lists| lists.iter().find(|l| l.id == list_id))
            .map(|l| l.name.clone())
            .unwrap_or_else(|| "Reading list".to_string());
        if let Some(picker) = self.picker.as_mut()
            && picker.mode == PickerMode::Lists
        {
            picker.drilled_list = Some((list_id, name));
            picker.input.clear();
            picker.base.clear();
            picker.entries.clear();
            picker.selected = 0;
            picker.loading = true;
            picker.error = None;
        }
        self.list_picker_preview = ListPickerPreview::default();
        vec![Cmd::LoadListItems { list_id }]
    }

    pub fn active_list_name(&self) -> String {
        self.active_list
            .and_then(|id| {
                self.lists
                    .value()
                    .and_then(|lists| lists.iter().find(|l| l.id == id))
            })
            .map(|l| l.name.clone())
            .unwrap_or_else(|| "Reading list".to_string())
    }

    pub fn add_title_to_active_list(&mut self) -> Vec<Cmd> {
        let Some(list_id) = self.active_list else {
            return vec![];
        };
        let Some(items) = self.list_items.value() else {
            return vec![];
        };
        let Some(title) = items.get(self.list_item_index).cloned() else {
            return vec![];
        };
        vec![Cmd::RemoveFromList { list_id, title }]
    }

    /// Items for all feed sections (deduped globally), so the feed can show
    /// all daily trivia in one dashboard-like view.
    pub fn feed_items_flat(&self) -> Vec<(usize, usize)> {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        self.home
            .value()
            .map(|feed| {
                let mut potd = Vec::new();
                let mut rest = Vec::new();
                for (si, section) in feed.sections.iter().enumerate() {
                    let target = if section.kind == crate::core::FeedKind::PictureOfTheDay {
                        &mut potd
                    } else {
                        &mut rest
                    };
                    for (ii, item) in section.items.iter().enumerate() {
                        let key = format!(
                            "{}:{}",
                            item.title.trim().to_lowercase(),
                            item.meta.clone().unwrap_or_default()
                        );
                        if seen.insert(key) {
                            target.push((si, ii));
                        }
                    }
                }
                potd.extend(rest);
                potd
            })
            .unwrap_or_default()
    }

    /// Top 5 trending article titles from the cached dynamic trending queue.
    pub fn trending_titles(&self) -> Vec<String> {
        self.trending_pool.iter().take(5).cloned().collect()
    }

    pub fn open_trending(&mut self, index: usize) -> Vec<Cmd> {
        let Some(title) = self.trending_pool.get(index).cloned() else {
            return vec![];
        };
        self.trending_consumed.insert(title.to_lowercase());
        self.trending_pool.retain(|t| t != &title);
        self.refill_trending_pool_from_home();
        self.open_article(title, true)
    }

    fn refill_trending_pool_from_home(&mut self) {
        let Some(feed) = self.home.value() else {
            return;
        };
        let titles = Self::extract_trending_titles(feed);
        let existing: std::collections::HashSet<String> = self
            .trending_pool
            .iter()
            .map(|t| t.to_lowercase())
            .collect();
        for title in titles {
            let key = title.to_lowercase();
            if self.trending_consumed.contains(&key) || existing.contains(&key) {
                continue;
            }
            self.trending_pool.push(title);
        }
    }

    fn update_trending_pool(&mut self, feed: &crate::core::Feed, date: NaiveDate) {
        let titles = Self::extract_trending_titles(feed);
        if titles.is_empty() {
            // Never wipe a known-good trending pool because of a transient/partial feed.
            return;
        }

        if self.trending_feed_date != Some(date) {
            self.trending_feed_date = Some(date);
            self.trending_consumed.clear();
            self.trending_pool = titles;
            return;
        }

        if self.trending_pool.is_empty() {
            self.trending_pool = titles
                .into_iter()
                .filter(|t| !self.trending_consumed.contains(&t.to_lowercase()))
                .collect();
            return;
        }

        let existing: std::collections::HashSet<String> = self
            .trending_pool
            .iter()
            .map(|t| t.to_lowercase())
            .collect();
        for title in titles {
            let key = title.to_lowercase();
            if self.trending_consumed.contains(&key) || existing.contains(&key) {
                continue;
            }
            self.trending_pool.push(title);
        }
    }

    fn extract_trending_titles(feed: &crate::core::Feed) -> Vec<String> {
        let Some(section) = feed
            .sections
            .iter()
            .find(|s| s.kind == crate::core::FeedKind::MostRead)
        else {
            tracing::debug!(
                sections = ?feed.sections.iter().map(|s| s.kind).collect::<Vec<_>>(),
                "no MostRead section in feed"
            );
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for item in &section.items {
            let title = item
                .meta
                .as_ref()
                .and_then(|m| m.strip_prefix("page:"))
                .map(str::to_string)
                .unwrap_or_else(|| item.title.clone());
            let key = title.trim().to_lowercase();
            if key.is_empty() || !seen.insert(key) {
                continue;
            }
            out.push(title);
        }
        tracing::debug!(count = out.len(), "extracted trending titles");
        out
    }

    pub fn move_feed_selection(&mut self, delta: i32) {
        let flat = self.feed_items_flat();
        if flat.is_empty() {
            return;
        }
        let current = flat
            .iter()
            .position(|&(si, ii)| si == self.feed_section && ii == self.feed_item)
            .unwrap_or(0) as i32;
        let next = (current + delta).clamp(0, flat.len() as i32 - 1) as usize;
        self.feed_section = flat[next].0;
        self.feed_item = flat[next].1;
    }

    pub fn activate_feed_selection(&mut self) -> Vec<Cmd> {
        let Some(feed) = self.home.value() else {
            return vec![];
        };
        let Some(section) = feed.sections.get(self.feed_section) else {
            return vec![];
        };
        let Some(item) = section.items.get(self.feed_item) else {
            return vec![];
        };
        if let Some(title) = item
            .meta
            .as_ref()
            .filter(|m| m.starts_with("page:"))
            .map(|m| m.trim_start_matches("page:").to_string())
        {
            self.open_article(title, false)
        } else if let Some(url) = &item.url {
            vec![Cmd::OpenUrl { url: url.clone() }]
        } else {
            self.open_article(item.title.clone(), false)
        }
    }

    pub fn activate_current(&mut self) -> Vec<Cmd> {
        match self.screen {
            Screen::Home => self.activate_feed_selection(),
            Screen::Bookmarks => {
                let title = self
                    .bookmarks
                    .value()
                    .and_then(|b| b.get(self.bookmark_index))
                    .map(|b| b.title.clone());
                title
                    .map(|t| self.open_article(t, false))
                    .unwrap_or_default()
            }
            Screen::History => {
                let title = self
                    .history
                    .value()
                    .and_then(|h| h.get(self.history_index))
                    .map(|h| h.title.clone());
                title
                    .map(|t| self.open_article(t, false))
                    .unwrap_or_default()
            }
            Screen::Lists => {
                let id = self
                    .lists
                    .value()
                    .and_then(|l| l.get(self.list_index))
                    .map(|l| l.id);
                id.map(|id| self.open_list(id)).unwrap_or_default()
            }
            Screen::ListDetail => {
                let title = self
                    .list_items
                    .value()
                    .and_then(|items| items.get(self.list_item_index))
                    .cloned();
                title
                    .map(|t| self.open_article(t, false))
                    .unwrap_or_default()
            }
            _ => vec![],
        }
    }

    pub fn handle_new_list_key(
        &mut self,
        code: crossterm::event::KeyCode,
        modifiers: crossterm::event::KeyModifiers,
    ) -> Vec<Cmd> {
        use crossterm::event::KeyCode;
        let Some(state) = self.new_list.as_mut() else {
            return vec![];
        };
        match code {
            KeyCode::Esc => {
                self.new_list = None;
                self.overlay = Overlay::None;
                self.pending_list_add = None;
                vec![]
            }
            KeyCode::Enter => {
                let name = state.input.text().trim().to_string();
                if name.is_empty() {
                    self.toast("reading list needs a name", true);
                    return vec![];
                }
                self.pending_list_add = state.add_title.clone();
                self.new_list = None;
                self.overlay = Overlay::None;
                vec![Cmd::CreateList { name }]
            }
            KeyCode::Backspace => {
                state.input.backspace();
                vec![]
            }
            KeyCode::Delete => {
                state.input.delete();
                vec![]
            }
            KeyCode::Left => {
                state.input.left();
                vec![]
            }
            KeyCode::Right => {
                state.input.right();
                vec![]
            }
            KeyCode::Home => {
                state.input.home();
                vec![]
            }
            KeyCode::End => {
                state.input.end();
                vec![]
            }
            KeyCode::Char(c) if !modifiers.contains(crossterm::event::KeyModifiers::CONTROL) => {
                state.input.insert(c);
                vec![]
            }
            _ => vec![],
        }
    }

    pub fn handle_overlay_key(
        &mut self,
        code: crossterm::event::KeyCode,
        modifiers: crossterm::event::KeyModifiers,
    ) -> Option<Vec<Cmd>> {
        use crossterm::event::KeyCode;
        match self.overlay {
            Overlay::NewList => Some(self.handle_new_list_key(code, modifiers)),
            Overlay::ConfirmDeleteList => Some(match code {
                KeyCode::Enter => {
                    if let Some(id) = self.confirm_list.take() {
                        vec![Cmd::DeleteList { list_id: id }]
                    } else {
                        vec![]
                    }
                }
                KeyCode::Esc | KeyCode::Char('n') => {
                    self.confirm_list = None;
                    self.overlay = Overlay::None;
                    vec![]
                }
                KeyCode::Char('y') => {
                    if let Some(id) = self.confirm_list.take() {
                        vec![Cmd::DeleteList { list_id: id }]
                    } else {
                        vec![]
                    }
                }
                _ => vec![],
            }),
            Overlay::ConfirmSaveLinks => Some(match code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    let titles = self.confirm_save_links.take().unwrap_or_default();
                    self.overlay = Overlay::None;
                    if titles.is_empty() {
                        vec![]
                    } else {
                        vec![Cmd::CacheArticles {
                            titles,
                            notify: true,
                        }]
                    }
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    self.confirm_save_links = None;
                    self.overlay = Overlay::None;
                    vec![]
                }
                _ => vec![],
            }),
            Overlay::Peek => match code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.overlay = Overlay::None;
                    self.peek = PeekState::default();
                    Some(vec![])
                }
                KeyCode::Enter => {
                    if let Some(target) = self.peek.target.clone()
                        && target.kind == LinkKind::Article
                    {
                        self.overlay = Overlay::None;
                        self.peek = PeekState::default();
                        Some(self.open_article(target.target, false))
                    } else {
                        Some(vec![])
                    }
                }
                KeyCode::Char('j')
                    if modifiers.contains(crossterm::event::KeyModifiers::CONTROL) =>
                {
                    self.peek.scroll = self.peek.scroll.saturating_add(1);
                    Some(vec![])
                }
                KeyCode::Char('k')
                    if modifiers.contains(crossterm::event::KeyModifiers::CONTROL) =>
                {
                    self.peek.scroll = self.peek.scroll.saturating_sub(1);
                    Some(vec![])
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.peek.scroll = self.peek.scroll.saturating_add(1);
                    Some(vec![])
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.peek.scroll = self.peek.scroll.saturating_sub(1);
                    Some(vec![])
                }
                KeyCode::PageDown | KeyCode::Char('d') => {
                    self.peek.scroll = self.peek.scroll.saturating_add(5);
                    Some(vec![])
                }
                KeyCode::PageUp | KeyCode::Char('u') => {
                    self.peek.scroll = self.peek.scroll.saturating_sub(5);
                    Some(vec![])
                }
                _ => None,
            },
            Overlay::Calendar => Some(self.handle_calendar_key(code)),
            Overlay::Help
            | Overlay::Activity
            | Overlay::Toc
            | Overlay::MediaViewer
            | Overlay::About
            | Overlay::Welcome => {
                Some(match code {
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') => {
                        self.overlay = Overlay::None;
                        self.media_viewer = None;
                        vec![]
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        if self.overlay == Overlay::Help {
                            self.help_scroll = self.help_scroll.saturating_add(1);
                        } else if self.overlay == Overlay::About {
                            self.about_scroll = self.about_scroll.saturating_add(1);
                        } else if self.overlay == Overlay::Welcome {
                            self.welcome_scroll = self.welcome_scroll.saturating_add(1);
                        } else if self.overlay == Overlay::Toc
                            && let Some(doc) = self.active_tab().and_then(|t| t.doc.as_ref())
                        {
                            self.toc_index =
                                (self.toc_index + 1).min(doc.toc.len().saturating_sub(1));
                        }
                        vec![]
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        if self.overlay == Overlay::Help {
                            self.help_scroll = self.help_scroll.saturating_sub(1);
                        } else if self.overlay == Overlay::About {
                            self.about_scroll = self.about_scroll.saturating_sub(1);
                        } else if self.overlay == Overlay::Welcome {
                            self.welcome_scroll = self.welcome_scroll.saturating_sub(1);
                        } else if self.overlay == Overlay::Toc {
                            self.toc_index = self.toc_index.saturating_sub(1);
                        }
                        vec![]
                    }
                    KeyCode::Enter if self.overlay == Overlay::Toc => {
                        if let Some(doc) = self.active_tab().and_then(|t| t.doc.as_ref())
                            && let Some(entry) = doc.toc.get(self.toc_index)
                        {
                            let line = entry.line;
                            self.scroll_to_article_line(line);
                            self.overlay = Overlay::None;
                        }
                        vec![]
                    }
                    KeyCode::Char(' ') if self.overlay == Overlay::MediaViewer => {
                        match self.media_viewer.as_ref().map(|spec| spec.kind) {
                            Some(MediaKind::Audio) => {
                                self.toggle_audio_playback();
                                vec![]
                            }
                            _ => vec![Cmd::VideoControl(VideoControl::PlayPause)],
                        }
                    }
                    KeyCode::Char('s') if self.overlay == Overlay::About || self.overlay == Overlay::Welcome => {
                        vec![Cmd::OpenUrl {
                            url: "https://github.com/craftty-org/gtw".to_string(),
                        }]
                    }
                    _ => vec![],
                })
            }
            _ => None,
        }
    }

    fn handle_calendar_key(&mut self, code: crossterm::event::KeyCode) -> Vec<Cmd> {
        use crossterm::event::KeyCode;
        match code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.overlay = Overlay::None;
                vec![]
            }
            KeyCode::Left | KeyCode::Char('h') => {
                self.calendar_move(-1);
                vec![]
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.calendar_move(1);
                vec![]
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.calendar_move(-7);
                vec![]
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.calendar_move(7);
                vec![]
            }
            KeyCode::PageUp | KeyCode::Char('[') => {
                self.calendar_move_months(-1);
                vec![]
            }
            KeyCode::PageDown | KeyCode::Char(']') => {
                self.calendar_move_months(1);
                vec![]
            }
            KeyCode::Home => {
                let cursor = self.calendar.cursor;
                if let Some(first) = cursor.with_day(1) {
                    self.calendar.cursor = first;
                }
                vec![]
            }
            KeyCode::End => {
                let cursor = self.calendar.cursor;
                let last = days_in_month(cursor.year(), cursor.month());
                if let Some(day) = cursor.with_day(last) {
                    self.calendar.cursor = day;
                }
                vec![]
            }
            KeyCode::Char('t') => {
                self.calendar.cursor = self.calendar.today;
                vec![]
            }
            KeyCode::Enter => {
                let date = self.calendar.cursor;
                self.jump_to_date(date)
            }
            _ => vec![],
        }
    }

    pub fn handle_key(
        &mut self,
        code: crossterm::event::KeyCode,
        modifiers: crossterm::event::KeyModifiers,
    ) -> Vec<Cmd> {
        use crossterm::event::KeyCode;

        if let Some(cmds) = self.handle_overlay_key(code, modifiers) {
            return cmds;
        }
        if self.overlay == Overlay::Peek {
            let nav_key = matches!(
                code,
                KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::PageUp
                    | KeyCode::PageDown
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::Char('j')
                    | KeyCode::Char('k')
                    | KeyCode::Char('h')
                    | KeyCode::Char('l')
                    | KeyCode::Char('g')
                    | KeyCode::Char('G')
                    | KeyCode::Char('d')
                    | KeyCode::Char('u')
                    | KeyCode::Char(' ')
            );
            if nav_key {
                self.overlay = Overlay::None;
                self.peek = PeekState::default();
            }
        }
        if self.picker.is_some() {
            return self.handle_picker_key(code, modifiers);
        }
        if self.finder.is_some() {
            return self.handle_finder_key(code, modifiers);
        }
        if modifiers.contains(crossterm::event::KeyModifiers::CONTROL) {
            match code {
                KeyCode::Char('c') => {
                    self.should_quit = true;
                    return vec![];
                }
                KeyCode::Char('p') => return self.open_search_picker(),
                KeyCode::Char('f') => {
                    return self.open_find_picker();
                }
                KeyCode::Char('o') => {
                    if self.screen == Screen::Article {
                        if let Some(tab) = self.active_tab() {
                            let url = format!(
                                "https://en.wikipedia.org/wiki/{}",
                                percent_encode_title(&tab.title)
                            );
                            return vec![Cmd::OpenUrl { url }];
                        }
                        return vec![];
                    }
                    return self.open_saved_picker();
                }
                KeyCode::Char('l') => return self.open_lists_picker(),
                KeyCode::Char('n') => {
                    self.start_new_list(None);
                    return vec![];
                }
                KeyCode::Char('k') => return self.peek_cursor_link(),
                KeyCode::Char('r') => return vec![Cmd::PurgeCache],
                KeyCode::Char('b') => {
                    self.show_nav_sidebar = !self.show_nav_sidebar;
                    self.toast(
                        if self.show_nav_sidebar {
                            "sidebar on"
                        } else {
                            "sidebar off"
                        },
                        false,
                    );
                    return vec![];
                }
                KeyCode::Char('t') => {
                    if self.screen == Screen::Article {
                        self.show_toc_sidebar = !self.show_toc_sidebar;
                        self.toast(
                            if self.show_toc_sidebar {
                                "TOC sidebar on"
                            } else {
                                "TOC sidebar off"
                            },
                            false,
                        );
                        return vec![];
                    }
                }
                KeyCode::Char('g') if self.screen == Screen::Article => {
                    return self.jump_related_article();
                }
                _ => {}
            }
        }
        if modifiers.contains(crossterm::event::KeyModifiers::ALT) {
            match code {
                KeyCode::Char(' ') => return self.open_nav_picker(),
                KeyCode::Char('`') => return self.open_tabs_picker(),
                KeyCode::Char('e') => {
                    if self.screen == Screen::Article {
                        return self.open_element_picker();
                    }
                }
                KeyCode::Char('d') => {
                    self.open_calendar();
                    return vec![];
                }
                KeyCode::Char('h') => return self.open_history_picker(),
                KeyCode::Char('l') => return self.open_lists_picker(),
                KeyCode::Char('o') => return self.open_saved_picker(),
                KeyCode::Char('t') => return self.open_theme_picker(),
                KeyCode::Char('a') => {
                    if self.screen == Screen::Article {
                        return self.add_highlighted_link_to_list();
                    }
                }
                KeyCode::Char('j') => {
                    if self.screen == Screen::Article {
                        return self.jump_link(true);
                    }
                }
                KeyCode::Char('k') => {
                    if self.screen == Screen::Article {
                        return self.jump_link(false);
                    }
                }
                KeyCode::Char('n') => {
                    if self.screen == Screen::Article {
                        self.jump_link_in_line(true);
                        return vec![];
                    }
                }
                KeyCode::Char('c') => {
                    if self.screen == Screen::Article
                        && self.active_tab().and_then(|t| t.doc.as_ref()).is_some()
                    {
                        self.overlay = Overlay::Toc;
                        self.toc_index = 0;
                    } else {
                        self.toast("table of contents is not ready yet", true);
                    }
                    return vec![];
                }
                KeyCode::Char('z') => {
                    self.toggle_zen_mode();
                    return vec![];
                }
                KeyCode::Char('=') | KeyCode::Char('+') => {
                    self.zen_dim = (self.zen_dim + 0.05).min(1.0);
                    self.toast(format!("zen dim {:.0}%", self.zen_dim * 100.0), false);
                    return vec![];
                }
                KeyCode::Char('-') => {
                    self.zen_dim = (self.zen_dim - 0.05).max(0.0);
                    self.toast(format!("zen dim {:.0}%", self.zen_dim * 100.0), false);
                    return vec![];
                }
                _ => {}
            }
        }
        match code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                vec![]
            }
            KeyCode::Esc => {
                if self.overlay != Overlay::None {
                    self.overlay = Overlay::None;
                    self.media_viewer = None;
                    return vec![];
                }
                if self.picker.is_some() {
                    self.close_picker();
                    return vec![];
                }
                match self.screen {
                    Screen::Article => {
                        if self.active_tab().and_then(|t| t.visual_anchor).is_some() {
                            self.clear_article_visual();
                            vec![]
                        } else {
                            self.remember_last_read();
                            self.screen = Screen::Home;
                            vec![]
                        }
                    }
                    Screen::ListDetail => {
                        self.screen = Screen::Lists;
                        self.active_list = None;
                        vec![Cmd::LoadLists]
                    }
                    _ => vec![],
                }
            }
            KeyCode::Char('/') => self.open_search_picker(),
            KeyCode::Char(':') | KeyCode::Char(';') => self.open_command_palette(),
            KeyCode::Char('?') => {
                self.overlay = Overlay::Help;
                self.help_scroll = 0;
                vec![]
            }
            KeyCode::Char('t') => self.next_theme(),
            KeyCode::Char('T') => self.prev_theme(),
            KeyCode::Char('b') => self.set_screen(Screen::Bookmarks),
            KeyCode::Char('y') if self.screen != Screen::Article => self.open_history_picker(),
            KeyCode::Char('y') if self.screen == Screen::Article => {
                if let Some(text) = self.yank_article_selection_text() {
                    self.clear_article_visual();
                    vec![Cmd::CopyToClipboard { text }]
                } else {
                    self.toast("nothing to copy", true);
                    vec![]
                }
            }
            KeyCode::Backspace => self.navigate_back(),
            KeyCode::Char('B') => self.toggle_bookmark_current(),
            KeyCode::Char('a') => self.add_current_to_list(),
            KeyCode::Char('n') => {
                self.start_new_list(None);
                vec![]
            }
            KeyCode::Char('r') => match self.screen {
                Screen::Home => self.load_feed(self.feed_date, true),
                Screen::Article => self.refresh_article(),
                _ => self.set_screen(self.screen),
            },
            KeyCode::Char('R') => {
                self.invalidate_layout();
                self.refresh_article()
            }

            KeyCode::Tab => {
                self.cycle_pane_focus(true);
                self.sync_nav_index();
                vec![]
            }
            KeyCode::BackTab => {
                self.cycle_pane_focus(false);
                self.sync_nav_index();
                vec![]
            }
            KeyCode::Char(']') if !modifiers.contains(crossterm::event::KeyModifiers::CONTROL) => {
                self.cycle_pane_focus(true);
                self.sync_nav_index();
                vec![]
            }
            KeyCode::Char('[') if !modifiers.contains(crossterm::event::KeyModifiers::CONTROL) => {
                self.cycle_pane_focus(false);
                self.sync_nav_index();
                vec![]
            }
            KeyCode::Char('x') if self.screen == Screen::Article => {
                if let Some(id) = self.active_tab {
                    self.close_tab(id);
                }
                vec![]
            }
            KeyCode::Char('v')
                if self.screen == Screen::Article
                    && !modifiers.contains(crossterm::event::KeyModifiers::CONTROL) =>
            {
                self.toggle_article_visual();
                vec![]
            }
            KeyCode::Char('1'..='9') => {
                if let KeyCode::Char(c) = code {
                    let idx = c.to_digit(10).unwrap_or(1) as usize - 1;
                    if idx < 5 {
                        let trending = self.trending_titles();
                        if idx < trending.len() {
                            return self.open_trending(idx);
                        }
                    }
                    if let Some(tab) = self.tabs.get(idx) {
                        return self.switch_tab(tab.id);
                    }
                }
                vec![]
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if self.pane_focus == PaneFocus::Nav {
                    self.nav_select_next(1);
                } else {
                    self.nav_down();
                }
                vec![]
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if self.pane_focus == PaneFocus::Nav {
                    self.nav_select_next(-1);
                } else {
                    self.nav_up();
                }
                vec![]
            }
            KeyCode::PageDown
                if self.screen == Screen::Article && self.pane_focus == PaneFocus::Content =>
            {
                self.move_article_cursor(self.article_view_height as i32 / 2);
                vec![]
            }
            KeyCode::PageUp
                if self.screen == Screen::Article && self.pane_focus == PaneFocus::Content =>
            {
                self.move_article_cursor(-(self.article_view_height as i32 / 2));
                vec![]
            }
            KeyCode::Char(' ') if self.screen == Screen::Article => {
                self.move_article_cursor(self.article_view_height as i32 / 2);
                vec![]
            }
            KeyCode::Char('g') => {
                if self.screen == Screen::Article {
                    self.move_article_cursor(-100000);
                } else {
                    self.nav_home();
                }
                vec![]
            }
            KeyCode::Char('G') => {
                if self.screen == Screen::Article {
                    self.move_article_cursor(100000);
                } else {
                    self.nav_end();
                }
                vec![]
            }
            KeyCode::Enter => {
                if self.pane_focus == PaneFocus::Nav {
                    self.activate_nav_selection()
                } else {
                    self.activate_current()
                }
            }
            KeyCode::Char('+') | KeyCode::Char('=') => {
                self.audio.volume = (self.audio.volume + 0.05).min(1.0);
                vec![]
            }
            KeyCode::Char('-') => {
                self.audio.volume = (self.audio.volume - 0.05).max(0.0);
                vec![]
            }
            KeyCode::Char('D') if self.screen == Screen::Lists => {
                if let Some(id) = self
                    .lists
                    .value()
                    .and_then(|l| l.get(self.list_index))
                    .map(|l| l.id)
                {
                    self.confirm_delete_list(id);
                }
                vec![]
            }
            KeyCode::Char('d') if self.screen == Screen::ListDetail => {
                self.add_title_to_active_list()
            }
            KeyCode::Char('c') if self.screen == Screen::ListDetail => self.open_lists_picker(),
            KeyCode::Left
                if self.screen == Screen::ListDetail && self.pane_focus == PaneFocus::Content =>
            {
                self.screen = Screen::Lists;
                self.active_list = None;
                vec![Cmd::LoadLists]
            }
            KeyCode::Left if self.screen == Screen::Home => self.feed_prev(),
            KeyCode::Right if self.screen == Screen::Home => self.feed_next(),
            _ => vec![],
        }
    }

    fn nav_down(&mut self) {
        match self.screen {
            Screen::Home => self.move_feed_selection(1),
            Screen::Article => self.move_article_cursor(1),
            Screen::Bookmarks => {
                self.bookmark_index = self.bookmark_index.saturating_add(1).min(
                    self.bookmarks
                        .value()
                        .map(|b| b.len().saturating_sub(1))
                        .unwrap_or(0),
                );
            }
            Screen::History => {
                self.history_index = self.history_index.saturating_add(1).min(
                    self.history
                        .value()
                        .map(|h| h.len().saturating_sub(1))
                        .unwrap_or(0),
                );
            }
            Screen::Lists => {
                self.list_index = self.list_index.saturating_add(1).min(
                    self.lists
                        .value()
                        .map(|l| l.len().saturating_sub(1))
                        .unwrap_or(0),
                );
            }
            Screen::ListDetail => {
                self.list_item_index = self.list_item_index.saturating_add(1).min(
                    self.list_items
                        .value()
                        .map(|l| l.len().saturating_sub(1))
                        .unwrap_or(0),
                );
            }
        }
    }

    fn nav_up(&mut self) {
        match self.screen {
            Screen::Home => self.move_feed_selection(-1),
            Screen::Article => self.move_article_cursor(-1),
            Screen::Bookmarks => self.bookmark_index = self.bookmark_index.saturating_sub(1),
            Screen::History => self.history_index = self.history_index.saturating_sub(1),
            Screen::Lists => self.list_index = self.list_index.saturating_sub(1),
            Screen::ListDetail => self.list_item_index = self.list_item_index.saturating_sub(1),
        }
    }

    fn nav_home(&mut self) {
        match self.screen {
            Screen::Home => self.move_feed_selection(-999),
            Screen::Article => self.move_article_cursor(-100000),
            Screen::Bookmarks => self.bookmark_index = 0,
            Screen::History => self.history_index = 0,
            Screen::Lists => self.list_index = 0,
            Screen::ListDetail => self.list_item_index = 0,
        }
    }

    fn nav_end(&mut self) {
        match self.screen {
            Screen::Home => self.move_feed_selection(999),
            Screen::Article => self.move_article_cursor(100000),
            Screen::Bookmarks => {
                self.bookmark_index = self
                    .bookmarks
                    .value()
                    .map(|b| b.len().saturating_sub(1))
                    .unwrap_or(0)
            }
            Screen::History => {
                self.history_index = self
                    .history
                    .value()
                    .map(|h| h.len().saturating_sub(1))
                    .unwrap_or(0)
            }
            Screen::Lists => {
                self.list_index = self
                    .lists
                    .value()
                    .map(|l| l.len().saturating_sub(1))
                    .unwrap_or(0)
            }
            Screen::ListDetail => {
                self.list_item_index = self
                    .list_items
                    .value()
                    .map(|l| l.len().saturating_sub(1))
                    .unwrap_or(0)
            }
        }
    }

    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> Vec<Cmd> {
        use crossterm::event::{MouseButton, MouseEventKind};
        let x = mouse.column;
        let y = mouse.row;
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                if self.picker.is_some() {
                    if let Some(picker) = self.picker.as_mut() {
                        picker.select_next();
                    }
                    self.preview_picker_theme();
                    return self.refresh_picker_preview();
                }
                if self.screen == Screen::Article {
                    self.scroll_article(3);
                } else if self.screen == Screen::Home {
                    self.move_feed_selection(1);
                } else {
                    self.nav_down();
                }
                vec![]
            }
            MouseEventKind::ScrollUp => {
                if self.picker.is_some() {
                    if let Some(picker) = self.picker.as_mut() {
                        picker.select_prev();
                    }
                    self.preview_picker_theme();
                    return self.refresh_picker_preview();
                }
                if self.screen == Screen::Article {
                    self.scroll_article(-3);
                } else if self.screen == Screen::Home {
                    self.move_feed_selection(-1);
                } else {
                    self.nav_up();
                }
                vec![]
            }
            MouseEventKind::Moved => {
                self.update_hover(x, y);
                vec![]
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let region = self.hit_at(x, y).cloned();
                let now = Instant::now();
                let double = self
                    .last_click
                    .map(|(t, lx, ly)| {
                        now.duration_since(t) < Duration::from_millis(420)
                            && lx.abs_diff(x) <= 1
                            && ly.abs_diff(y) <= 1
                    })
                    .unwrap_or(false);
                self.last_click = Some((now, x, y));
                if let Some(region) = region {
                    return self.activate_hit(region.action, double);
                }
                vec![]
            }
            MouseEventKind::Down(MouseButton::Middle) => {
                if let Some(region) = self.hit_at(x, y).cloned() {
                    match region.action {
                        HitAction::ArticleLink(LinkTarget {
                            kind: LinkKind::Article,
                            target,
                            ..
                        }) => {
                            return self.open_article(target, true);
                        }
                        HitAction::FeedItem { section, item } => {
                            self.feed_section = section;
                            self.feed_item = item;
                            return self.activate_feed_selection();
                        }
                        _ => {}
                    }
                }
                vec![]
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if let Some(region) = self.hit_at(x, y).cloned()
                    && let HitAction::ArticleLink(LinkTarget {
                        kind: LinkKind::Article,
                        target,
                        ..
                    }) = region.action
                {
                    return self.open_article(target, true);
                }
                vec![]
            }
            _ => vec![],
        }
    }

    fn hit_at(&self, x: u16, y: u16) -> Option<&HitRegion> {
        self.hitmap
            .iter()
            .filter(|r| r.contains(x, y))
            .max_by_key(|r| r.z)
    }

    fn update_hover(&mut self, x: u16, y: u16) {
        let region = self.hit_at(x, y).cloned();
        if let Some(region) = region {
            if let HitAction::ArticleLink(target) = &region.action {
                let same_target = self
                    .hover
                    .as_ref()
                    .map(|h| h.target == *target)
                    .unwrap_or(false);
                if same_target {
                    if let Some(hover) = self.hover.as_mut() {
                        hover.x = x;
                        hover.y = y;
                    }
                } else {
                    self.hover = Some(Hover {
                        target: target.clone(),
                        x,
                        y,
                    });
                }
            } else {
                self.hover = None;
            }
        } else {
            self.hover = None;
        }
    }

    pub fn activate_hit(&mut self, action: HitAction, double: bool) -> Vec<Cmd> {
        match action {
            HitAction::Sidebar(screen) => self.set_screen(screen),

            HitAction::FeedItem { section, item } => {
                self.feed_section = section;
                self.feed_item = item;
                if double {
                    self.open_article(
                        self.home
                            .value()
                            .and_then(|f| f.sections.get(section))
                            .and_then(|s| s.items.get(item))
                            .map(|i| i.title.clone())
                            .unwrap_or_default(),
                        true,
                    )
                } else {
                    self.activate_feed_selection()
                }
            }
            HitAction::FeedPrev => self.feed_prev(),
            HitAction::FeedNext => self.feed_next(),
            HitAction::OpenCalendar => {
                self.open_calendar();
                vec![]
            }
            HitAction::ResumeLastRead => self.jump_back(),
            HitAction::CalendarDay(date) => {
                self.calendar.cursor = date;
                self.jump_to_date(date)
            }
            HitAction::CalendarMonth(delta) => {
                self.calendar_move_months(delta);
                vec![]
            }
            HitAction::ArticleLink(target) => match target.kind {
                LinkKind::Article => self.open_article(target.target, double),
                LinkKind::External | LinkKind::Media => vec![Cmd::OpenUrl { url: target.target }],
                LinkKind::Citation => vec![],
            },
            HitAction::ArticleMedia(key) => {
                let (kind, url) = parse_media_key(&key);
                self.overlay = Overlay::MediaViewer;
                self.media_viewer = Some(MediaSpec::new(url, kind));
                vec![]
            }
            HitAction::Toc(index) => {
                if let Some(doc) = self.active_tab().and_then(|t| t.doc.as_ref())
                    && let Some(entry) = doc.toc.get(index)
                {
                    let line = entry.line;
                    self.scroll_to_article_line(line);
                    self.overlay = Overlay::None;
                }
                vec![]
            }
            HitAction::PickerEntry(index) => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.selected = index;
                    let action = picker.selected_entry().map(|e| e.action.clone());
                    if let Some(action) = action {
                        return self.activate_picker_action(action);
                    }
                }
                vec![]
            }
            HitAction::PickerNewList => {
                let title = self.pending_list_add.clone();
                self.close_picker();
                self.start_new_list(title);
                vec![]
            }
            HitAction::PickerClose => {
                self.close_picker();
                vec![]
            }
            HitAction::PickerElementFilter(filter) => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.element_filter = filter;
                    picker.apply_element_filter();
                }
                vec![]
            }
            HitAction::BookmarkRow(index) => {
                self.bookmark_index = index;
                self.activate_current()
            }
            HitAction::HistoryRow(index) => {
                self.history_index = index;
                self.activate_current()
            }
            HitAction::ListRow(index) => {
                self.list_index = index;
                vec![]
            }
            HitAction::ListOpen(id) => self.open_list(id),
            HitAction::ListDelete(id) => {
                self.confirm_delete_list(id);
                vec![]
            }
            HitAction::ListItemRow(index) => {
                self.list_item_index = index;
                self.activate_current()
            }

            HitAction::CloseOverlay | HitAction::HelpClose | HitAction::ActivityClose => {
                self.overlay = Overlay::None;
                self.media_viewer = None;
                self.confirm_list = None;
                self.confirm_save_links = None;
                self.new_list = None;
                vec![]
            }
            HitAction::PeekClose => {
                self.overlay = Overlay::None;
                self.peek = PeekState::default();
                vec![]
            }

            HitAction::MediaPlayPause => match self.media_viewer.as_ref().map(|spec| spec.kind) {
                Some(MediaKind::Audio) => {
                    self.toggle_audio_playback();
                    vec![]
                }
                _ => vec![Cmd::VideoControl(VideoControl::PlayPause)],
            },
            HitAction::MediaSeek(pct) => vec![Cmd::VideoControl(VideoControl::Seek(pct))],
            HitAction::NewListSubmit => self.handle_new_list_key(
                crossterm::event::KeyCode::Enter,
                crossterm::event::KeyModifiers::NONE,
            ),
            HitAction::ConfirmDelete(yes) => {
                if yes {
                    if let Some(id) = self.confirm_list.take() {
                        vec![Cmd::DeleteList { list_id: id }]
                    } else {
                        vec![]
                    }
                } else {
                    self.confirm_list = None;
                    self.overlay = Overlay::None;
                    vec![]
                }
            }
            HitAction::ConfirmSaveLinks(yes) => {
                if yes {
                    let titles = self.confirm_save_links.take().unwrap_or_default();
                    self.overlay = Overlay::None;
                    if titles.is_empty() {
                        vec![]
                    } else {
                        vec![Cmd::CacheArticles {
                            titles,
                            notify: true,
                        }]
                    }
                } else {
                    self.confirm_save_links = None;
                    self.overlay = Overlay::None;
                    vec![]
                }
            }
        }
    }

    pub fn save_open_tabs_offline(&mut self) -> Vec<Cmd> {
        let mut seen = std::collections::HashSet::new();
        let mut titles = Vec::new();
        for tab in &self.tabs {
            let title = tab.title.trim();
            if title.is_empty() {
                continue;
            }
            let key = title.to_ascii_lowercase();
            if seen.insert(key) {
                titles.push(title.to_string());
            }
        }
        if titles.is_empty() {
            self.toast("no open tabs to save", true);
            return vec![];
        }
        vec![Cmd::CacheArticles {
            titles,
            notify: true,
        }]
    }

    fn current_page_article_links(&self) -> Vec<String> {
        let Some(tab) = self.active_tab() else {
            return vec![];
        };
        let Some(article) = tab.article.value() else {
            return vec![];
        };

        fn push_link(
            out: &mut Vec<String>,
            seen: &mut std::collections::HashSet<String>,
            target: &LinkTarget,
        ) {
            if target.kind != LinkKind::Article {
                return;
            }
            let title = target.target.trim();
            if title.is_empty() {
                return;
            }
            let key = title.to_ascii_lowercase();
            if seen.insert(key) {
                out.push(title.to_string());
            }
        }

        fn walk_inlines(
            out: &mut Vec<String>,
            seen: &mut std::collections::HashSet<String>,
            inlines: &[crate::core::Inline],
        ) {
            for inline in inlines {
                if let InlineKind::Link(target) = &inline.kind {
                    push_link(out, seen, target);
                }
            }
        }

        fn walk_blocks(
            out: &mut Vec<String>,
            seen: &mut std::collections::HashSet<String>,
            blocks: &[Block],
        ) {
            for block in blocks {
                match block {
                    Block::Heading { inlines, .. } | Block::Paragraph(inlines) => {
                        walk_inlines(out, seen, inlines)
                    }
                    Block::List { items, .. } => {
                        for item in items {
                            walk_inlines(out, seen, item);
                        }
                    }
                    Block::Quote(inner) => walk_blocks(out, seen, inner),
                    _ => {}
                }
            }
        }

        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        walk_blocks(&mut out, &mut seen, &article.blocks);
        out
    }

    pub fn save_page_links_offline(&mut self) -> Vec<Cmd> {
        let titles = self.current_page_article_links();
        if titles.is_empty() {
            self.toast("no linked Wikipedia articles found on this page", true);
            return vec![];
        }
        const PROMPT_THRESHOLD: usize = 20;
        if titles.len() > PROMPT_THRESHOLD {
            self.confirm_save_links = Some(titles.clone());
            self.overlay = Overlay::ConfirmSaveLinks;
            return vec![];
        }
        vec![Cmd::CacheArticles {
            titles,
            notify: true,
        }]
    }

    pub fn remember_last_read(&mut self) {
        if let Some(tab) = self.active_tab() {
            self.last_read = Some((tab.title.clone(), tab.scroll, tab.cursor_line));
        }
    }

    pub fn jump_back(&mut self) -> Vec<Cmd> {
        let Some((title, scroll, cursor)) = self.last_read.clone() else {
            self.toast("no previous article to jump back to", true);
            return vec![];
        };
        let cmds = self.open_article(title, false);
        if let Some(tab) = self.active_tab_mut() {
            tab.pending_restore = Some((scroll, cursor));
        }
        cmds
    }

    fn navigate_back(&mut self) -> Vec<Cmd> {
        match self.screen {
            Screen::Home => self.jump_back(),
            Screen::Article => {
                if self.active_tab().and_then(|t| t.visual_anchor).is_some() {
                    self.clear_article_visual();
                    vec![]
                } else {
                    self.remember_last_read();
                    self.screen = Screen::Home;
                    vec![]
                }
            }
            Screen::ListDetail => {
                self.screen = Screen::Lists;
                self.active_list = None;
                vec![Cmd::LoadLists]
            }
            Screen::Bookmarks | Screen::History | Screen::Lists => {
                self.screen = Screen::Home;
                vec![]
            }
        }
    }

    pub fn session_path() -> std::path::PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("gtw")
            .join("session.json")
    }

    pub fn save_session(&self) {
        if !self.config.general.restore_session {
            let _ = std::fs::remove_file(Self::session_path());
            return;
        }
        #[derive(serde::Serialize)]
        struct SavedTab {
            title: String,
            scroll: u16,
            cursor_line: usize,
            pinned: bool,
            bookmarked: bool,
        }
        #[derive(serde::Serialize)]
        struct SavedSession {
            tabs: Vec<SavedTab>,
            active: Option<String>,
            last_read: Option<(String, u16, usize)>,
            feed_date: String,
            screen: String,
        }
        let tabs = self
            .tabs
            .iter()
            .map(|t| SavedTab {
                title: t.title.clone(),
                scroll: t.scroll,
                cursor_line: t.cursor_line,
                pinned: t.pinned,
                bookmarked: t.bookmarked,
            })
            .collect::<Vec<_>>();
        let active = self.active_tab.and_then(|id| {
            self.tabs
                .iter()
                .find(|t| t.id == id)
                .map(|t| t.title.clone())
        });
        let screen = match self.screen {
            Screen::Home => "home",
            Screen::Article => "article",
            Screen::Bookmarks => "bookmarks",
            Screen::History => "history",
            Screen::Lists => "lists",
            Screen::ListDetail => "list_detail",
        };
        let session = SavedSession {
            tabs,
            active,
            last_read: self.last_read.clone(),
            feed_date: self.feed_date.to_string(),
            screen: screen.to_string(),
        };
        if let Some(parent) = Self::session_path().parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(body) = serde_json::to_string_pretty(&session) {
            let _ = std::fs::write(Self::session_path(), body);
        }
    }

    pub fn restore_session(&mut self) -> Vec<Cmd> {
        if !self.config.general.restore_session {
            return vec![];
        }
        #[derive(serde::Deserialize)]
        struct SavedTab {
            title: String,
            #[serde(default)]
            scroll: u16,
            #[serde(default)]
            cursor_line: usize,
            #[serde(default)]
            pinned: bool,
            #[serde(default)]
            bookmarked: bool,
        }
        #[derive(serde::Deserialize)]
        struct SavedSession {
            #[serde(default)]
            tabs: Vec<SavedTab>,
            active: Option<String>,
            last_read: Option<(String, u16, usize)>,
            #[serde(default, rename = "feed_date")]
            _feed_date: Option<String>,
            screen: Option<String>,
        }
        let Ok(body) = std::fs::read_to_string(Self::session_path()) else {
            return vec![];
        };
        let Ok(session) = serde_json::from_str::<SavedSession>(&body) else {
            return vec![];
        };
        self.last_read = session.last_read;
        // Always show the current day's feed on startup.
        self.feed_date = chrono::Local::now().date_naive();
        let mut cmds = Vec::new();
        let active_title = session.active.clone();
        let mut seen = std::collections::HashSet::new();
        let mut restored: Vec<(TabId, String)> = Vec::new();
        for tab in session.tabs {
            let title = tab.title.trim().to_string();
            let key = title.to_lowercase();
            if title.is_empty() || !seen.insert(key) {
                continue;
            }
            let tab_id = self.create_tab(title.clone());
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                t.pending_restore = Some((tab.scroll, tab.cursor_line));
                t.pinned = tab.pinned;
                t.bookmarked = tab.bookmarked;
            }
            restored.push((tab_id, title));
        }
        if let Some(active) = active_title.as_deref() {
            let active_key = active.trim().to_lowercase();
            if let Some(id) = self
                .tabs
                .iter()
                .find(|t| t.title.trim().to_lowercase() == active_key)
                .map(|t| t.id)
            {
                self.active_tab = Some(id);
            }
        }
        if self.active_tab.is_none() {
            self.active_tab = self.tabs.last().map(|t| t.id);
        }

        // Load only the active (last opened) tab; others load lazily on switch.
        if let Some(active_id) = self.active_tab {
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == active_id) {
                let req = RequestId::new();
                let title = tab.title.clone();
                tab.request = req;
                tab.article = Loadable::Loading {
                    stage: LoadStage::Connecting,
                    progress: None,
                    started_at: Instant::now(),
                    previous: None,
                    cancel: tokio_util::sync::CancellationToken::new(),
                };
                self.start_activity(
                    req,
                    ActivityKind::FetchArticle,
                    title.clone(),
                    SurfaceId::Article,
                    true,
                );
                cmds.push(Cmd::LoadArticle {
                    req,
                    tab: active_id,
                    title,
                    refresh: false,
                });
            }
        }

        if !self.tabs.is_empty() {
            self.screen = match session.screen.as_deref() {
                Some("article") => Screen::Article,
                _ => Screen::Article,
            };
        }
        cmds
    }
}

fn loadable_from_result<T>(result: Result<T, LoadError>) -> Loadable<T> {
    match result {
        Ok(value) => Loadable::ready(value, Source::Network),
        Err(err) => Loadable::failed(err),
    }
}

fn load_welcome_changelog() -> Vec<String> {
    let candidates = [
        std::path::PathBuf::from("CHANGELOG.md"),
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("CHANGELOG.md")))
            .unwrap_or_default(),
    ];
    for p in candidates {
        if p.as_os_str().is_empty() {
            continue;
        }
        if let Ok(s) = std::fs::read_to_string(&p) {
            return s.lines().map(|l| l.to_string()).collect();
        }
    }
    Vec::new()
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn parse_media_key(key: &str) -> (MediaKind, String) {
    if let Some(rest) = key.strip_prefix("math:") {
        return (MediaKind::Math, rest.to_string());
    }
    for (prefix, kind) in [
        ("image:", MediaKind::Image),
        ("animation:", MediaKind::Gif),
        ("vector:", MediaKind::Svg),
        ("audio:", MediaKind::Audio),
        ("video:", MediaKind::Video),
        ("document:", MediaKind::Document),
    ] {
        if let Some(rest) = key.strip_prefix(prefix) {
            return (kind, rest.to_string());
        }
    }
    (MediaKind::Image, key.to_string())
}

pub fn math_key(tex: &str, light: bool) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(tex.as_bytes());
    hasher.update([light as u8]);
    format!("math:{:x}", hasher.finalize())
}

/// Remove duplicate entries from the article-outline buckets. Two entries with
/// the same filter, label and action are the same destination, so only the
/// first (topmost in the document) is kept.
fn dedupe_elements(
    entries: Vec<(ElementFilter, PickerEntry)>,
) -> Vec<(ElementFilter, PickerEntry)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(entries.len());
    for (filter, entry) in entries {
        let key = format!(
            "{:?}|{}|{:?}",
            filter,
            entry.label.to_lowercase(),
            entry.action
        );
        if seen.insert(key) {
            out.push((filter, entry));
        }
    }
    out
}

fn strip_snippet(snippet: &str) -> String {
    let mut out = String::with_capacity(snippet.len());
    let mut in_tag = false;
    for c in snippet.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn percent_encode_title(title: &str) -> String {
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
    utf8_percent_encode(&title.replace(' ', "_"), NON_ALPHANUMERIC).to_string()
}

fn relative_time(ts: i64) -> String {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let delta = (now - ts).max(0);
    if delta < 60 {
        "just now".to_string()
    } else if delta < 3600 {
        format!("{}m ago", delta / 60)
    } else if delta < 86_400 {
        format!("{}h ago", delta / 3600)
    } else {
        format!("{}d ago", delta / 86_400)
    }
}

fn bytes_label(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod picker_tests {
    use super::*;
    use crate::core::{ReadingList, Source};

    #[test]
    fn add_to_list_picker_uses_add_actions() {
        let mut state = AppState::new(crate::core::Config::default(), false);
        state.lists = Loadable::ready(
            vec![ReadingList {
                id: 7,
                name: "Systems".to_string(),
                created_at: 0,
                item_count: 2,
            }],
            Source::Local,
        );
        state.open_add_to_list("Rust".to_string());
        let entries = &state.picker.as_ref().expect("picker").entries;
        assert!(entries.iter().any(|entry| {
            matches!(entry.action, PickerAction::AddToList(7)) && entry.label == "Systems"
        }));
    }

    #[test]
    fn nav_picker_lists_destinations() {
        let mut state = AppState::new(crate::core::Config::default(), false);
        state.open_nav_picker();
        let picker = state.picker.as_ref().expect("picker");
        assert_eq!(picker.mode, PickerMode::Navigation);
        assert!(
            picker
                .entries
                .iter()
                .any(|entry| matches!(entry.action, PickerAction::GoTo(Screen::Home)))
        );
        assert!(picker.entries.iter().any(|entry| {
            matches!(entry.action, PickerAction::RunCommand(CommandKind::Themes))
        }));
    }

    #[test]
    fn element_filter_cycles_buckets() {
        let mut picker = Picker::new(PickerMode::ArticleElements);
        picker.element_base = vec![
            (
                ElementFilter::RelatedLinks,
                PickerEntry::new("Rust", "link", PickerAction::ScrollToLine(0)),
            ),
            (
                ElementFilter::Headings,
                PickerEntry::new("History", "heading", PickerAction::ScrollToLine(1)),
            ),
            (
                ElementFilter::Code,
                PickerEntry::new("rust code", "code", PickerAction::ScrollToLine(2)),
            ),
        ];
        picker.apply_element_filter();
        assert_eq!(picker.entries.len(), 1);
        assert_eq!(picker.entries[0].label, "Rust");

        picker.cycle_element_filter(true);
        assert_eq!(picker.element_filter, ElementFilter::Headings);
        assert_eq!(picker.entries[0].label, "History");

        picker.cycle_element_filter(false);
        assert_eq!(picker.element_filter, ElementFilter::RelatedLinks);
        assert_eq!(picker.entries[0].label, "Rust");
    }
}
