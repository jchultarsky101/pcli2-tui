//! Application state: the folder tree model, the asset list, and the
//! key/message handling that drives them.
//!
//! The UI thread owns an [`App`]. Network work happens in the API worker
//! ([`crate::api`]); the worker sends [`crate::api::UiMsg`]s back and the app
//! folds them into state. Keys are translated to [`crate::api::ApiCommand`]s.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

use pcli2::configuration::{
    Configuration, default_api_base_url, default_auth_base_url, default_ui_base_url,
};
use pcli2::folder_hierarchy::FolderHierarchy;

use crate::api::{ApiCommand, ErrorOperation, UiMsg};
use crate::theme::{THEMES, Theme, load_theme, save_theme};
use crate::ui::{UiState, asset_row_at, on_tree_marker, pane_areas, tree_row_at};

/// How far one mouse-wheel notch moves the cursor.
const WHEEL_STEP: usize = 3;
/// How many columns `←`/`→` (or a touchpad swipe) scroll the asset grid.
const H_SCROLL_STEP: u16 = 4;
/// The folder tree's share of the pane row, in percent: the divider `[`/`]`
/// moves. The asset pane takes whatever is left.
const DEFAULT_TREE_PERCENT: u16 = 40;
/// The bounds the divider moves within — neither pane is ever squeezed out.
const MIN_TREE_PERCENT: u16 = 10;
const MAX_TREE_PERCENT: u16 = 90;
/// How far one `[`/`]` press moves the divider, in percent.
const TREE_RESIZE_STEP: u16 = 5;

/// The last failure, kept until a success of the same operation clears it.
/// The header shows a chip for it and `e` opens the full overlay.
#[derive(Debug, Clone)]
pub struct ErrorInfo {
    /// What failed — the UI names the failure with its label.
    pub operation: ErrorOperation,
    /// The raw message, shown whole (word-wrapped) in the overlay.
    pub message: String,
}

/// One visible row in the folder tree.
#[derive(Debug, Clone)]
pub struct TreeRow {
    /// Indentation level (0 = the synthetic root).
    pub depth: usize,
    /// The folder's UUID. `None` is the synthetic tenant root (`/`), which has
    /// no UUID of its own.
    pub uuid: Option<Uuid>,
    pub name: String,
    /// Whether this folder has any subfolders.
    pub has_children: bool,
    /// Whether this folder is currently expanded.
    pub expanded: bool,
    /// Whether this row is the last child among its siblings. Picks the
    /// `└─` connector instead of `├─`.
    pub is_last: bool,
    /// One entry per ancestor level, outermost first: `true` when that
    /// ancestor still has later siblings below it, so this row keeps drawing
    /// its `│` guide at that level instead of blank space.
    pub guides: Vec<bool>,
}

/// One row in the asset grid. The fields mirror the grid's columns
/// (Name · Assembly · Type · Status · Created · Updated · UUID) so sorting and
/// rendering read the same shape.
#[derive(Debug, Clone)]
pub struct AssetRow {
    pub name: String,
    /// The asset's UUID, hyphenated lowercase (`"0d9ff1e6-…"`). The stable
    /// identifier of the asset, shown in the UUID column and sortable.
    pub uuid: String,
    pub is_assembly: bool,
    /// The file extension (the part of the name after the last dot), e.g.
    /// `"glb"`. The API's own `file_type` is near-constant (`"model"`), so the
    /// extension from the name is the useful "type".
    pub extension: Option<String>,
    pub status: String,
    /// Creation timestamp, ISO 8601 (`"2026-05-10T22:24:09.169Z"`). Lexicographic
    /// order on the raw string is chronological order.
    pub created_at: Option<String>,
    /// Last-update timestamp, ISO 8601.
    pub updated_at: Option<String>,
}

/// One row in the search results grid. A superset of [`AssetRow`]: every
/// column the folder grid shows (Name · Assembly · Type · Status · Created ·
/// Updated · UUID) is here, plus the asset's path — search is tenant-wide, so
/// where the match lives is context the folder grid never needed — and the
/// similarity percentage a geometric match carries.
#[derive(Debug, Clone)]
pub struct SearchRow {
    pub name: String,
    /// The asset's UUID, hyphenated lowercase (`"0d9ff1e6-…"`), as in the
    /// folder grid's UUID column.
    pub uuid: String,
    /// The asset's full path, e.g. `/0_WEBINAR_DEMO/rivet.glb`.
    pub path: String,
    pub is_assembly: bool,
    pub extension: Option<String>,
    pub status: String,
    /// Creation timestamp, ISO 8601.
    pub created_at: Option<String>,
    /// Last-update timestamp, ISO 8601.
    pub updated_at: Option<String>,
    /// The similarity percentage (0.0–100.0) of a geometric match. `None` for
    /// a text match, which carries no similarity.
    pub similarity: Option<f64>,
}

/// One tenant of an environment, for the environment picker. The worker lists
/// the tenants the user is enabled in; the picker selects among them.
#[derive(Debug, Clone)]
pub struct TenantRow {
    pub uuid: Uuid,
    /// The tenant's short name — the identifier `pcli2 --tenant` takes.
    pub name: String,
    /// The tenant's display name, which may be empty or match the short name.
    pub display: String,
}

/// One environment of the configuration, for the environment picker's first
/// stage. `remembered_tenant` is the tenant the environment last had active —
/// what switching to it would bring back — and `is_active` marks the
/// environment the configuration currently names.
#[derive(Debug, Clone)]
pub struct PickerEnvRow {
    pub name: String,
    pub remembered_tenant: Option<Uuid>,
    pub is_active: bool,
}

/// Which list the environment picker is showing. It walks environment →
/// tenant: [`Environments`] lists the configured environments, [`Tenants`] the
/// tenants of the one the cursor settled on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerStage {
    Environments,
    Tenants,
}

/// A dialog opened from the environment picker's environment stage: the
/// step-by-step add wizard (`a`) or the delete confirmation (`d`). Both are
/// modal over the picker's lists and take the keys until they are answered;
/// the picker behind them stays open.
#[derive(Debug, Clone)]
pub enum PickerDialog {
    /// The step-by-step add-environment wizard.
    Add(AddWizard),
    /// The delete confirmation for the named environment.
    Delete(String),
}

/// The field the add wizard is typing. The three URL fields start at PCLI2's
/// own defaults, so Enter accepts them unless the user types an override.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddStep {
    Name,
    ApiUrl,
    UiUrl,
    AuthUrl,
}

/// The add wizard's state: the field being typed and the fields collected so
/// far. `error` is a validation message for the current field, shown in the
/// box; it is cleared on every keypress.
#[derive(Debug, Clone)]
pub struct AddWizard {
    pub step: AddStep,
    pub name: String,
    pub api_base_url: String,
    pub ui_base_url: String,
    pub auth_base_url: String,
    pub error: Option<String>,
}

impl AddWizard {
    /// A wizard with the name empty and the three URLs at PCLI2's defaults.
    fn new() -> Self {
        Self {
            step: AddStep::Name,
            name: String::new(),
            api_base_url: default_api_base_url(),
            ui_base_url: default_ui_base_url(),
            auth_base_url: default_auth_base_url(),
            error: None,
        }
    }

    /// The field being typed at the current step.
    fn current_field(&mut self) -> &mut String {
        match self.step {
            AddStep::Name => &mut self.name,
            AddStep::ApiUrl => &mut self.api_base_url,
            AddStep::UiUrl => &mut self.ui_base_url,
            AddStep::AuthUrl => &mut self.auth_base_url,
        }
    }

    /// The text of the field being typed, for the renderer.
    pub fn current_text(&self) -> &str {
        match self.step {
            AddStep::Name => &self.name,
            AddStep::ApiUrl => &self.api_base_url,
            AddStep::UiUrl => &self.ui_base_url,
            AddStep::AuthUrl => &self.auth_base_url,
        }
    }

    /// The label of the field being typed, for the box's title.
    pub fn step_label(&self) -> &'static str {
        match self.step {
            AddStep::Name => "name",
            AddStep::ApiUrl => "API base URL",
            AddStep::UiUrl => "UI base URL",
            AddStep::AuthUrl => "auth base URL",
        }
    }

    /// The step's one-based number and the field count, for the box's title.
    pub fn step_number(&self) -> (usize, usize) {
        let index = match self.step {
            AddStep::Name => 0,
            AddStep::ApiUrl => 1,
            AddStep::UiUrl => 2,
            AddStep::AuthUrl => 3,
        };
        (index + 1, 4)
    }
}

/// What the add wizard did with a keypress: stay open (with the wizard to put
/// back), submit (the last field was accepted — the caller sends it), or
/// cancel (the wizard closes back to the picker's lists).
enum AddWizardStep {
    Stay(AddWizard),
    Submit(AddWizard),
    Cancel,
}

/// The URL to write for an add-wizard field: the trimmed input, or PCLI2's
/// default when the field was left empty, so no URL on disk is ever blank.
fn url_or_default(typed: &str, default: String) -> String {
    if typed.is_empty() {
        default
    } else {
        typed.to_string()
    }
}

/// The field the sign-in modal is typing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInStep {
    ClientId,
    ClientSecret,
}

/// The sign-in modal's state: the field being typed and what has been typed
/// so far. It is modal over everything — it is the remedy for a connection
/// that cannot authenticate — and it opens by itself when the worker finds no
/// usable credentials, or from the error overlay (`l`) otherwise.
#[derive(Debug, Clone)]
pub struct SignIn {
    pub step: SignInStep,
    pub client_id: String,
    pub client_secret: String,
    /// The environment to sign in to, for the box's title.
    pub env: Option<String>,
    /// Why the modal opened — the failure that needs a sign-in. `None` when
    /// the modal was opened from the error overlay, whose message the user
    /// has just read.
    pub reason: Option<String>,
    /// A sign-in attempt that failed, shown in place of the explanation.
    pub error: Option<String>,
    /// True while the sign-in request is in flight: every key except Ctrl-c
    /// is ignored until the answer arrives.
    pub submitting: bool,
}

impl SignIn {
    /// A modal with both fields empty.
    fn new(env: Option<String>, reason: Option<String>) -> Self {
        Self {
            step: SignInStep::ClientId,
            client_id: String::new(),
            client_secret: String::new(),
            env,
            reason,
            error: None,
            submitting: false,
        }
    }

    /// The field being typed at the current step.
    fn current_field(&mut self) -> &mut String {
        match self.step {
            SignInStep::ClientId => &mut self.client_id,
            SignInStep::ClientSecret => &mut self.client_secret,
        }
    }

    /// The field being typed at the current step, for the renderer.
    pub fn current_text(&self) -> &str {
        match self.step {
            SignInStep::ClientId => &self.client_id,
            SignInStep::ClientSecret => &self.client_secret,
        }
    }

    /// The label of the field being typed, for the box's title.
    pub fn step_label(&self) -> &'static str {
        match self.step {
            SignInStep::ClientId => "client id",
            SignInStep::ClientSecret => "client secret",
        }
    }

    /// The step's one-based number and the field count, for the box's title.
    pub fn step_number(&self) -> (usize, usize) {
        let index = match self.step {
            SignInStep::ClientId => 0,
            SignInStep::ClientSecret => 1,
        };
        (index + 1, 2)
    }

    /// The secret never reaches the screen: the renderer shows one `•` per
    /// character instead.
    pub fn masked_text(&self) -> String {
        "•".repeat(self.client_secret.chars().count())
    }
}

/// Every field of one asset, for the details popup (`d`) and the clipboard
/// (`y`). Built from whichever grid the asset came from: a folder row carries
/// no path (the folder it lives in is already on screen), a search row
/// carries the tenant-wide path.
#[derive(Debug, Clone)]
pub struct AssetDetail {
    pub name: String,
    pub uuid: String,
    /// The asset's full path, e.g. `/0_WEBINAR_DEMO/rivet.glb`. `None` for a
    /// folder-view asset: the folder grid never carried paths, and deriving
    /// one from the open folder risks a format mismatch with the tenant API's
    /// own paths.
    pub path: Option<String>,
    pub is_assembly: bool,
    pub extension: Option<String>,
    pub status: String,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

impl From<&AssetRow> for AssetDetail {
    fn from(row: &AssetRow) -> Self {
        AssetDetail {
            name: row.name.clone(),
            uuid: row.uuid.clone(),
            path: None,
            is_assembly: row.is_assembly,
            extension: row.extension.clone(),
            status: row.status.clone(),
            created_at: row.created_at.clone(),
            updated_at: row.updated_at.clone(),
        }
    }
}

impl From<&SearchRow> for AssetDetail {
    fn from(row: &SearchRow) -> Self {
        AssetDetail {
            name: row.name.clone(),
            uuid: row.uuid.clone(),
            path: Some(row.path.clone()),
            is_assembly: row.is_assembly,
            extension: row.extension.clone(),
            status: row.status.clone(),
            created_at: row.created_at.clone(),
            updated_at: row.updated_at.clone(),
        }
    }
}

impl AssetDetail {
    /// The detail's fields as `(label, value)` pairs, in display order. Fields
    /// the asset has no value for (a missing timestamp, a name without an
    /// extension) are left out, so the popup and the clipboard text agree:
    /// what you see is what you copy.
    pub fn lines(&self) -> Vec<(&'static str, String)> {
        let mut lines = vec![("Name", self.name.clone()), ("UUID", self.uuid.clone())];
        if let Some(path) = &self.path {
            lines.push(("Path", path.clone()));
        }
        lines.push((
            "Assembly",
            if self.is_assembly { "yes" } else { "no" }.to_string(),
        ));
        if let Some(extension) = &self.extension {
            lines.push(("Type", extension.clone()));
        }
        lines.push(("Status", self.status.clone()));
        if let Some(created_at) = &self.created_at {
            lines.push(("Created", created_at.clone()));
        }
        if let Some(updated_at) = &self.updated_at {
            lines.push(("Updated", updated_at.clone()));
        }
        lines
    }

    /// The clipboard text: every field, one per line (`y` copies this).
    pub fn to_clipboard_text(&self) -> String {
        self.lines()
            .into_iter()
            .map(|(label, value)| format!("{label}: {value}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// A column of the asset grid that can be sorted on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortColumn {
    #[default]
    Name,
    Assembly,
    Type,
    Status,
    Created,
    Updated,
    Uuid,
    /// The search grid's Path column — where a tenant-wide match lives.
    Path,
    /// The geometric grid's Similarity column — the match percentage.
    Similarity,
}

impl SortColumn {
    /// The folder grid's sortable columns, in the order `s` cycles through
    /// them. This is also the grid's left-to-right column order (the renderer
    /// and the sorter read the same shape).
    pub const ALL: [SortColumn; 7] = [
        SortColumn::Name,
        SortColumn::Assembly,
        SortColumn::Type,
        SortColumn::Status,
        SortColumn::Created,
        SortColumn::Updated,
        SortColumn::Uuid,
    ];

    /// The search grid's sortable columns: the folder grid's plus Path, in
    /// the grid's left-to-right order.
    pub const SEARCH: [SortColumn; 8] = [
        SortColumn::Name,
        SortColumn::Path,
        SortColumn::Assembly,
        SortColumn::Type,
        SortColumn::Status,
        SortColumn::Created,
        SortColumn::Updated,
        SortColumn::Uuid,
    ];

    /// The geometric grid's sortable columns: the search grid's plus
    /// Similarity, in the grid's left-to-right order.
    pub const SEARCH_GEO: [SortColumn; 9] = [
        SortColumn::Name,
        SortColumn::Path,
        SortColumn::Assembly,
        SortColumn::Type,
        SortColumn::Status,
        SortColumn::Created,
        SortColumn::Updated,
        SortColumn::Uuid,
        SortColumn::Similarity,
    ];

    /// The next column in the cycle (wraps around).
    pub fn next(self) -> SortColumn {
        self.next_in(&Self::ALL)
    }

    /// The next column in `cycle` after this one (wraps around). A column
    /// outside the cycle — it cannot be, the state is only set from one —
    /// restarts the cycle.
    pub fn next_in(self, cycle: &[SortColumn]) -> SortColumn {
        let index = cycle.iter().position(|c| *c == self).unwrap_or(0);
        cycle[(index + 1) % cycle.len()]
    }

    /// The header label for this column.
    pub fn label(self) -> &'static str {
        match self {
            SortColumn::Name => "Name",
            SortColumn::Assembly => "Assembly",
            SortColumn::Type => "Type",
            SortColumn::Status => "Status",
            SortColumn::Created => "Created",
            SortColumn::Updated => "Updated",
            SortColumn::Uuid => "UUID",
            SortColumn::Path => "Path",
            SortColumn::Similarity => "Similarity",
        }
    }
}

/// The file extension of a name (the part after the last `.`), for the Type
/// column. `None` when the name has no dot.
pub fn file_extension(name: &str) -> Option<String> {
    name.rsplit_once('.')
        .map(|(_, extension)| extension.to_string())
        .filter(|extension| !extension.is_empty())
}

/// A byte count in human-readable form for the status line: `847 B`, `1.2 MB`.
/// Under 1 KiB it is a plain byte count; above it the count is divided by 1024
/// per step and shown with one decimal place.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// A destination path in `dir` for a file named `name` that overwrites nothing:
/// `name` itself when it is free, else `name (1)`, `name (2)`, … before the
/// extension. PCLI2 streams a download into `<name>.part` and renames it into
/// place only once it has arrived whole, so a transfer in flight holds the name
/// too — both are treated as taken.
pub fn unique_dest(dir: &Path, name: &str) -> PathBuf {
    let base = dir.join(name);
    if !dest_taken(&base) {
        return base;
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !extension.is_empty() => {
            (stem.to_string(), format!(".{extension}"))
        }
        _ => (name.to_string(), String::new()),
    };
    let mut index = 1;
    loop {
        let candidate = dir.join(format!("{stem} ({index}){extension}"));
        if !dest_taken(&candidate) {
            return candidate;
        }
        index += 1;
    }
}

/// Whether `dest` is taken: the file is there, or a download of it is in flight
/// (PCLI2's `<name>.part` temporary file).
fn dest_taken(dest: &Path) -> bool {
    if dest.exists() {
        return true;
    }
    dest.file_name().is_some_and(|name| {
        dest.with_file_name(format!("{}.part", name.to_string_lossy()))
            .exists()
    })
}

/// Which pane has keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Tree,
    Assets,
}

/// One entry in the file picker's directory listing.
#[derive(Debug, Clone)]
pub struct FileEntry {
    /// The entry's name, not its full path.
    pub name: String,
    /// Whether this is a directory: the picker descends into it on Enter.
    pub is_dir: bool,
    /// The synthetic `..` row that goes up one level. It is not a real entry.
    pub is_parent: bool,
}

/// The open file picker (`u`): a modal that browses the local filesystem so a
/// file can be chosen for upload. It opens in the download directory and walks
/// down into folders or picks a file. The directory is read on the UI thread —
/// a local `read_dir` is fast, and the picker is only open while it is being
/// used.
#[derive(Debug)]
pub struct FilePicker {
    /// The directory being browsed.
    pub dir: PathBuf,
    /// The directory's entries: `..` first (when not at the filesystem root),
    /// then folders, then files, each in alphabetical order.
    pub entries: Vec<FileEntry>,
    /// Index into `entries`.
    pub cursor: usize,
    /// A failure to read the directory, shown in place of the list.
    pub error: Option<String>,
}

pub struct App {
    /// The full folder hierarchy, once loaded.
    hierarchy: Option<FolderHierarchy>,
    /// UUIDs of expanded folders. The synthetic root is always expanded and is
    /// not tracked here.
    expanded: HashSet<Uuid>,
    /// The flattened, visible tree rows (rebuilt whenever the hierarchy or the
    /// expanded set changes).
    rows: Vec<TreeRow>,
    /// Index into `rows`.
    cursor: usize,

    focus: Focus,

    /// The folder tree's share of the pane row, in percent. `[`/`]` move the
    /// divider; the asset pane takes whatever is left.
    tree_percent: u16,

    /// Assets of the selected folder.
    assets: Vec<AssetRow>,
    /// The column the assets are currently sorted by, and whether that sort is
    /// descending. `s` cycles the column, `S` flips the direction.
    sort_column: SortColumn,
    sort_desc: bool,
    /// The folder the current `assets` belong to (`None` = tenant root). Used to
    /// discard stale results when folders are switched quickly. Shared with the
    /// renderer's tests, which open a folder to check the error overlay.
    pub(crate) assets_folder: Option<Option<Uuid>>,
    assets_loading: bool,
    asset_cursor: usize,
    /// Horizontal scroll offset of the asset grid, in columns. The grid is
    /// rendered at its natural width and this shifts the visible window; the
    /// renderer clamps it to the grid's actual overflow, so only the lower
    /// bound (zero) is enforced here.
    asset_h_scroll: u16,

    /// True while the search input box is open (`/`). While it is open every
    /// key types into the query, so the global and pane keys stay frozen.
    search_input: bool,
    /// The text being typed into the search input box.
    search_text: String,
    /// True while the search results window is open. The window is modal over
    /// the folder view: it takes every key except quit and the ones that act
    /// on it.
    search_results: bool,
    /// The query the results window shows. `r` re-runs it; a result whose
    /// echoed query differs is discarded when it arrives.
    search_query: String,
    /// The rows of the results window, in the API's relevance order.
    search_rows: Vec<SearchRow>,
    /// True when the limit cut the result set short (more matches exist).
    search_truncated: bool,
    /// Index into `search_rows`.
    search_cursor: usize,
    /// Horizontal scroll offset of the results grid, in columns (the grid can
    /// be wider than the window; the Name column stays frozen, as in the
    /// folder grid).
    search_h_scroll: u16,
    /// True while the help pane is open (`?`). It is modal over everything
    /// but the error overlay: every key closes it or quits, nothing
    /// underneath moves while it is open.
    help_open: bool,
    /// True while a search request is in flight.
    search_loading: bool,
    /// True while the geometric threshold box is open (`m`). While it is open
    /// every key types into the threshold, so nothing else moves.
    geo_input: bool,
    /// The threshold being typed into the box.
    threshold_text: String,
    /// True while the results window shows geometric matches rather than text
    /// matches: the window grows a Similarity column and says what it is
    /// similar *to*.
    search_geometric: bool,
    /// The column the search results are sorted by, or `None` while they are in
    /// the API's own order (relevance for a text search, similarity for a
    /// geometric one) — the window's natural order, shown until `s` sorts it.
    /// Each run starts unsorted; the sort is a view of the current results.
    search_sort: Option<SortColumn>,
    /// Whether the search results' sort is descending.
    search_sort_desc: bool,
    /// The geometric search's reference: `(asset uuid, name, threshold)`. Set
    /// when `m` opens the threshold box, updated when the search runs. `r`
    /// re-runs it, the box pre-fills its threshold, and a result whose
    /// reference differs is discarded when it arrives.
    geo_reference: Option<(Uuid, String, f64)>,

    /// True while the environment picker (`E`) is open. It is modal over
    /// everything but the error overlay: it walks environment → tenant and
    /// switches the configuration's active selection.
    picker_open: bool,
    /// Which list the picker is showing.
    picker_stage: PickerStage,
    /// The configured environments, read when the picker opened.
    picker_envs: Vec<PickerEnvRow>,
    /// Index into `picker_envs`.
    picker_env_cursor: usize,
    /// The environment the picker is listing tenants for (`None` in the
    /// environment stage).
    picker_env: Option<String>,
    /// The tenants of `picker_env`, once they arrive.
    picker_tenants: Vec<TenantRow>,
    /// Index into `picker_tenants`.
    picker_tenant_cursor: usize,
    /// True while the tenant listing is in flight.
    picker_tenants_loading: bool,
    /// A tenant-listing failure, shown in place of the list.
    picker_error: Option<String>,
    /// The tenant `picker_env` remembers (what switching to it would bring
    /// back), highlighted in the tenant stage.
    picker_remembered_tenant: Option<Uuid>,
    /// A dialog opened from the picker's environment stage — the add wizard
    /// (`a`) or the delete confirmation (`d`) — `None` while the picker shows
    /// its lists. It is modal over them.
    picker_dialog: Option<PickerDialog>,

    /// The colour palette the UI renders with.
    theme: Theme,
    /// True while the theme picker (`t`) is open. It is modal over everything
    /// but the error overlay: it lists the built-in themes and previews the
    /// one under the cursor live.
    theme_picker_open: bool,
    /// Index into [`THEMES`].
    theme_picker_cursor: usize,
    /// The theme the UI was wearing when the theme picker opened, so Esc can
    /// put it back when the pick is abandoned.
    theme_picker_original: Theme,

    /// The open file picker (`u`), `None` while it is closed. It is modal over
    /// everything but the error overlay: it browses the local filesystem so a
    /// file can be chosen for upload into the folder whose assets are shown.
    file_picker: Option<FilePicker>,
    /// The last download request, so `r` can retry it: `(asset uuid, name,
    /// dest)`.
    last_download: Option<(String, String, PathBuf)>,
    /// The last upload request, so `r` can retry it: `(file path, folder uuid)`.
    last_upload: Option<(PathBuf, Uuid)>,

    /// How many rows a PageUp/PageDown jump moves. The event loop keeps this in
    /// step with the tree pane's height (see `crate::ui::page_size`).
    page_size: usize,

    tenant_name: Option<String>,
    env: Option<String>,
    /// Transient status line text.
    status: String,
    /// The last failure, shown as a header chip until a success of the same
    /// operation clears it. `e` opens the full overlay for it.
    error: Option<ErrorInfo>,
    /// True while the error overlay is open. The overlay is modal: it takes
    /// every key except quit and retry, and the mouse is ignored.
    error_overlay: bool,
    /// The open sign-in modal, `None` while it is closed. It is modal over
    /// everything: it opens by itself when the worker finds no usable
    /// credentials, and from the error overlay (`l`) otherwise.
    sign_in: Option<SignIn>,
    /// The asset the details popup (`d`) shows, `None` while it is closed.
    /// The popup is modal over everything but the error overlay: it can be
    /// opened from the folder grid or from the open search results window.
    detail: Option<AssetDetail>,
    /// True until the first folder tree has arrived.
    loading: bool,
    /// True while an API request is in flight — from the moment a command is
    /// sent until the matching response is folded in. Drives the header
    /// activity spinner.
    request_in_flight: bool,
    /// What the in-flight request is, shown beside the spinner ("Connecting",
    /// "Refreshing tree", "Loading assets").
    request_label: String,
    /// The spinner's animation frame, advanced by the event loop each tick.
    spinner_frame: usize,

    pub should_quit: bool,
}

impl App {
    pub fn new() -> Self {
        App {
            hierarchy: None,
            expanded: HashSet::new(),
            rows: Vec::new(),
            cursor: 0,
            focus: Focus::Tree,
            tree_percent: DEFAULT_TREE_PERCENT,
            assets: Vec::new(),
            sort_column: SortColumn::default(),
            sort_desc: false,
            assets_folder: None,
            assets_loading: false,
            asset_cursor: 0,
            asset_h_scroll: 0,
            search_input: false,
            search_text: String::new(),
            search_results: false,
            search_query: String::new(),
            search_rows: Vec::new(),
            search_truncated: false,
            search_cursor: 0,
            search_h_scroll: 0,
            help_open: false,
            search_loading: false,
            geo_input: false,
            threshold_text: String::new(),
            search_geometric: false,
            search_sort: None,
            search_sort_desc: false,
            geo_reference: None,
            picker_open: false,
            picker_stage: PickerStage::Environments,
            picker_envs: Vec::new(),
            picker_env_cursor: 0,
            picker_env: None,
            picker_tenants: Vec::new(),
            picker_tenant_cursor: 0,
            picker_tenants_loading: false,
            picker_error: None,
            picker_remembered_tenant: None,
            picker_dialog: None,
            theme: load_theme(),
            theme_picker_open: false,
            theme_picker_cursor: 0,
            theme_picker_original: Theme::default(),
            file_picker: None,
            last_download: None,
            last_upload: None,
            page_size: 10,
            tenant_name: None,
            env: None,
            status: "Connecting to Physna...".to_string(),
            error: None,
            error_overlay: false,
            sign_in: None,
            detail: None,
            loading: true,
            request_in_flight: true,
            request_label: "Connecting".to_string(),
            spinner_frame: 0,
            should_quit: false,
        }
    }

    // ----- queries used by the renderer -----

    pub fn rows(&self) -> &[TreeRow] {
        &self.rows
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn focus(&self) -> Focus {
        self.focus
    }

    /// The folder tree's share of the pane row, in percent.
    pub fn tree_percent(&self) -> u16 {
        self.tree_percent
    }

    pub fn assets(&self) -> &[AssetRow] {
        &self.assets
    }

    pub fn asset_cursor(&self) -> usize {
        self.asset_cursor
    }

    /// The horizontal scroll offset of the asset grid, in columns.
    pub fn asset_h_scroll(&self) -> u16 {
        self.asset_h_scroll
    }

    /// Scroll the asset grid horizontally by `delta` columns (`←`/`→` and the
    /// touchpad's ScrollLeft/ScrollRight call this). The renderer clamps the
    /// offset to the grid's actual overflow, so only the lower bound is kept
    /// here; the offset resets whenever a different folder's assets load.
    pub fn scroll_assets_h(&mut self, delta: i32) {
        self.asset_h_scroll = (self.asset_h_scroll as i32 + delta).max(0) as u16;
    }

    /// True while the search input box is open (`/`).
    pub fn search_input_open(&self) -> bool {
        self.search_input
    }

    /// The text being typed into the search input box.
    pub fn search_text(&self) -> &str {
        &self.search_text
    }

    /// True while the search results window is open.
    pub fn search_results_open(&self) -> bool {
        self.search_results
    }

    /// The query the results window shows.
    pub fn search_query(&self) -> &str {
        &self.search_query
    }

    /// The rows of the results window, in relevance order.
    pub fn search_rows(&self) -> &[SearchRow] {
        &self.search_rows
    }

    /// True when the limit cut the result set short (more matches exist).
    pub fn search_truncated(&self) -> bool {
        self.search_truncated
    }

    /// Index into the results rows.
    pub fn search_cursor(&self) -> usize {
        self.search_cursor
    }

    /// The horizontal scroll offset of the results grid, in columns.
    pub fn search_h_scroll(&self) -> u16 {
        self.search_h_scroll
    }

    /// Scroll the results grid horizontally by `delta` columns (`←`/`→`). The
    /// renderer clamps the offset to the grid's actual overflow, so only the
    /// lower bound (zero) is enforced here.
    pub fn scroll_search_h(&mut self, delta: i32) {
        self.search_h_scroll = (self.search_h_scroll as i32 + delta).max(0) as u16;
    }

    /// True while a search request is in flight.
    pub fn search_loading(&self) -> bool {
        self.search_loading
    }

    /// True while the geometric threshold box is open (`m`).
    pub fn geo_input_open(&self) -> bool {
        self.geo_input
    }

    /// True while the help pane is open (`?`).
    pub fn help_open(&self) -> bool {
        self.help_open
    }

    /// The threshold being typed into the box.
    pub fn threshold_text(&self) -> &str {
        &self.threshold_text
    }

    /// True while the results window shows geometric matches rather than text
    /// matches.
    pub fn search_geometric(&self) -> bool {
        self.search_geometric
    }

    /// The reference asset's name, for the geometric window's title: what the
    /// matches are similar *to*.
    pub fn geo_reference_name(&self) -> Option<&str> {
        self.geo_reference
            .as_ref()
            .map(|(_, name, _)| name.as_str())
    }

    /// The column the search results are sorted by, or `None` while they are
    /// in the API's own order.
    pub fn search_sort_column(&self) -> Option<SortColumn> {
        self.search_sort
    }

    /// Whether the search results' sort is descending.
    pub fn search_sort_desc(&self) -> bool {
        self.search_sort_desc
    }

    /// True when the last failure was a search — the results window uses this
    /// to say "search failed" instead of pretending to have no matches.
    pub fn search_load_failed(&self) -> bool {
        matches!(
            self.error.as_ref().map(|e| e.operation),
            Some(ErrorOperation::Searching | ErrorOperation::GeometricSearching)
        )
    }

    /// The column the asset grid is sorted by, and whether it is descending.
    pub fn sort_column(&self) -> SortColumn {
        self.sort_column
    }

    pub fn sort_desc(&self) -> bool {
        self.sort_desc
    }

    pub fn assets_loading(&self) -> bool {
        self.assets_loading
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn tenant_name(&self) -> Option<&str> {
        self.tenant_name.as_deref()
    }

    pub fn env(&self) -> Option<&str> {
        self.env.as_deref()
    }

    /// True while the environment picker is open.
    pub fn picker_open(&self) -> bool {
        self.picker_open
    }

    /// Which list the environment picker is showing.
    pub fn picker_stage(&self) -> PickerStage {
        self.picker_stage
    }

    /// The configured environments the picker lists (stage one).
    pub fn picker_envs(&self) -> &[PickerEnvRow] {
        &self.picker_envs
    }

    /// Index into [`Self::picker_envs`].
    pub fn picker_env_cursor(&self) -> usize {
        self.picker_env_cursor
    }

    /// The environment the picker is listing tenants for (stage two).
    pub fn picker_env(&self) -> Option<&str> {
        self.picker_env.as_deref()
    }

    /// The tenants of [`Self::picker_env`] the picker lists (stage two).
    pub fn picker_tenants(&self) -> &[TenantRow] {
        &self.picker_tenants
    }

    /// Index into [`Self::picker_tenants`].
    pub fn picker_tenant_cursor(&self) -> usize {
        self.picker_tenant_cursor
    }

    /// True while the tenant listing is in flight.
    pub fn picker_tenants_loading(&self) -> bool {
        self.picker_tenants_loading
    }

    /// A tenant-listing failure, shown in place of the list.
    pub fn picker_error(&self) -> Option<&str> {
        self.picker_error.as_deref()
    }

    /// The tenant `picker_env` remembers, highlighted in the tenant stage.
    pub fn picker_remembered_tenant(&self) -> Option<Uuid> {
        self.picker_remembered_tenant
    }

    /// The dialog opened from the picker's environment stage (the add wizard
    /// or the delete confirmation), if any.
    pub fn picker_dialog(&self) -> Option<&PickerDialog> {
        self.picker_dialog.as_ref()
    }

    /// The colour palette the UI renders with.
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// True while the theme picker (`t`) is open.
    pub fn theme_picker_open(&self) -> bool {
        self.theme_picker_open
    }

    /// Index into [`THEMES`] of the theme under the theme picker's cursor.
    pub fn theme_picker_cursor(&self) -> usize {
        self.theme_picker_cursor
    }

    /// The open file picker (`u`), if any.
    pub fn file_picker(&self) -> Option<&FilePicker> {
        self.file_picker.as_ref()
    }

    /// True while the file picker is open.
    pub fn file_picker_open(&self) -> bool {
        self.file_picker.is_some()
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    /// The last failure, if any (drives the header chip and the overlay).
    pub fn error(&self) -> Option<&ErrorInfo> {
        self.error.as_ref()
    }

    /// True while the error overlay is open.
    pub fn error_overlay_open(&self) -> bool {
        self.error_overlay
    }

    /// The open sign-in modal, if any.
    pub fn sign_in(&self) -> Option<&SignIn> {
        self.sign_in.as_ref()
    }

    /// True while the sign-in modal is open.
    pub fn sign_in_open(&self) -> bool {
        self.sign_in.is_some()
    }

    /// The asset the details popup shows, if it is open.
    pub fn detail(&self) -> Option<&AssetDetail> {
        self.detail.as_ref()
    }

    /// True while the details popup is open.
    pub fn detail_open(&self) -> bool {
        self.detail.is_some()
    }

    /// True when the last failure was an asset listing — the asset pane uses
    /// this to say "load failed" instead of pretending to be empty.
    pub fn assets_load_failed(&self) -> bool {
        self.error
            .as_ref()
            .is_some_and(|e| e.operation == ErrorOperation::ListingAssets)
    }

    /// True when the folder tree itself could not be loaded — the tree pane
    /// uses this to say "load failed" instead of showing an empty tree.
    pub fn tree_load_failed(&self) -> bool {
        matches!(
            self.error.as_ref().map(|e| e.operation),
            Some(
                ErrorOperation::Connecting
                    | ErrorOperation::LoadingTree
                    | ErrorOperation::RefreshingTree
            )
        )
    }

    /// True while an API request is in flight (drives the header spinner).
    pub fn request_in_flight(&self) -> bool {
        self.request_in_flight
    }

    /// What the in-flight request is, for the spinner's label.
    pub fn request_label(&self) -> &str {
        &self.request_label
    }

    /// The spinner's current animation frame.
    pub fn spinner_frame(&self) -> usize {
        self.spinner_frame
    }

    /// Advance the spinner animation. The event loop calls this each tick so
    /// the dots keep moving while a request is in flight.
    pub fn tick_spinner(&mut self) {
        self.spinner_frame = self.spinner_frame.wrapping_add(1);
    }

    /// The canonical path of the folder whose assets are shown, with the leading
    /// slash that Physna paths use (`FolderHierarchy` returns it without one).
    pub fn active_folder_path(&self) -> String {
        match self.assets_folder {
            Some(Some(uuid)) => self
                .hierarchy
                .as_ref()
                .and_then(|h| h.get_path_for_folder(&uuid))
                .map(|p| format!("/{}", p))
                .unwrap_or_else(|| "/?".to_string()),
            Some(None) => "/".to_string(),
            None => "-".to_string(),
        }
    }

    /// The UUID of the folder whose assets are shown, for marking that row in
    /// the tree. `None` is the tenant root (or nothing selected yet).
    pub fn active_folder_uuid(&self) -> Option<Uuid> {
        match self.assets_folder {
            Some(Some(uuid)) => Some(uuid),
            _ => None,
        }
    }

    /// The path segments of the folder under the tree cursor, for the breadcrumb
    /// line: `["Assembly", "parts"]` for `/Assembly/parts`. Empty for the
    /// synthetic tenant root or before the tree has loaded.
    pub fn breadcrumb_segments(&self) -> Vec<String> {
        let Some(uuid) = self.rows.get(self.cursor).and_then(|row| row.uuid) else {
            return Vec::new();
        };
        let Some(hierarchy) = &self.hierarchy else {
            return Vec::new();
        };
        match hierarchy.get_path_for_folder(&uuid) {
            Some(path) => path
                .split('/')
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect(),
            None => Vec::new(),
        }
    }

    /// Set how many rows a PageUp/PageDown jump moves. The event loop calls this
    /// with the tree pane's on-screen height so paging matches the viewport.
    pub fn set_page_size(&mut self, rows: usize) {
        self.page_size = rows.max(1);
    }

    // ----- key handling -----

    /// Fold a key event into state, sending any resulting API commands. Returns
    /// `true` when the app should quit.
    pub fn handle_key(&mut self, key: KeyEvent, cmd_tx: &UnboundedSender<ApiCommand>) -> bool {
        // The sign-in modal is modal over everything: it is the remedy for a
        // connection that cannot authenticate, and it opens by itself when
        // the worker finds no usable credentials.
        if self.sign_in.is_some() {
            return self.handle_sign_in_key(key, cmd_tx);
        }

        // The error overlay is modal: it takes every key except quit and
        // retry. Navigation underneath stays frozen until it is dismissed.
        if self.error_overlay {
            match key.code {
                KeyCode::Esc | KeyCode::Char('e') | KeyCode::Enter => {
                    self.error_overlay = false;
                }
                KeyCode::Char('q') => {
                    self.should_quit = true;
                    return true;
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.should_quit = true;
                    return true;
                }
                KeyCode::Char('r') => self.retry(cmd_tx),
                // `l` opens the sign-in modal: the credentials this
                // connection needs. The failure stays in state, so `r` still
                // retries it once the modal is dismissed.
                KeyCode::Char('l') => {
                    self.error_overlay = false;
                    self.sign_in = Some(SignIn::new(self.env.clone(), None));
                }
                _ => {}
            }
            return false;
        }

        // The file picker is modal over everything but the error overlay: it
        // browses the local filesystem and takes every key except the ones that
        // act on it. Navigation underneath stays frozen until it is dismissed.
        if self.file_picker.is_some() {
            return self.handle_file_picker_key(key, cmd_tx);
        }

        // The environment picker is modal over everything but the error
        // overlay: it walks environment → tenant and takes every key except
        // the ones that act on it. Navigation underneath stays frozen until
        // it is dismissed or a switch reconnects.
        if self.picker_open {
            return self.handle_picker_key(key, cmd_tx);
        }

        // The theme picker is modal over everything but the error overlay: it
        // lists the themes and previews the one under the cursor, taking every
        // key except the ones that act on it. Navigation underneath stays
        // frozen until it is dismissed.
        if self.theme_picker_open {
            return self.handle_theme_picker_key(key);
        }

        // The help pane is modal over everything but the error overlay: it
        // takes every key except the ones that act on it (`?`/Esc close,
        // q/Ctrl-c quit). Navigation underneath stays frozen until it is
        // dismissed.
        if self.help_open {
            return self.handle_help_key(key);
        }

        // The details popup is modal over everything but the error overlay:
        // it takes every key except the ones that act on it (`y` copies the
        // fields, Esc closes, q/Ctrl-c quit). Navigation underneath stays
        // frozen until it is dismissed.
        if self.detail.is_some() {
            match key.code {
                KeyCode::Esc => {
                    self.detail = None;
                }
                KeyCode::Char('y') => self.copy_detail(),
                KeyCode::Char('?') => {
                    self.help_open = true;
                }
                KeyCode::Char('q') => {
                    self.should_quit = true;
                    return true;
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.should_quit = true;
                    return true;
                }
                _ => {}
            }
            return false;
        }

        // The geometric threshold box is modal over everything but the error
        // overlay and the details popup: every key types into the threshold
        // except the ones that act on it (Enter runs, Esc cancels, Ctrl-c
        // quits).
        if self.geo_input {
            return self.handle_geo_input_key(key, cmd_tx);
        }

        // The search input box is modal over the folder view: every key types
        // into the query except the ones that act on it (Enter, Esc, Ctrl-c).
        if self.search_input {
            return self.handle_search_input_key(key, cmd_tx);
        }

        // The search results window is modal over the folder view: it takes
        // every key except quit and the ones that act on it.
        if self.search_results {
            return self.handle_search_results_key(key, cmd_tx);
        }

        // Global keys first.
        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                return true;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true;
                return true;
            }
            KeyCode::Char('r') => {
                self.retry(cmd_tx);
                return false;
            }
            // `E` opens the environment picker: view the configured
            // environments and tenants and switch the active selection.
            KeyCode::Char('E') => {
                self.open_picker();
                return false;
            }
            // `t` opens the theme picker: the colour palette the UI renders
            // with, previewed live as the cursor moves.
            KeyCode::Char('t') => {
                self.open_theme_picker();
                return false;
            }
            // The header chip's "e to view": reopen the overlay for the last
            // failure.
            KeyCode::Char('e') if self.error.is_some() => {
                self.error_overlay = true;
                return false;
            }
            // `/` opens the search input box, from either pane.
            KeyCode::Char('/') => {
                self.search_input = true;
                self.search_text.clear();
                return false;
            }
            // `d` opens the details popup for the selected asset — from the
            // folder grid or from the open search results window, whichever
            // pane has focus. It does nothing when there is no asset to show
            // (the status line says so).
            KeyCode::Char('d') => {
                self.open_detail();
                return false;
            }
            // `m` opens the geometric threshold box for the selected asset:
            // the same asset context as `d`.
            KeyCode::Char('m') => {
                self.open_geo_input();
                return false;
            }
            // `o` downloads the selected asset to the download directory — the
            // same asset context as `d`/`m`, from the folder grid or the open
            // search results window.
            KeyCode::Char('o') => {
                self.start_download(cmd_tx);
                return false;
            }
            // `u` opens the file picker: choose a local file to upload into the
            // folder whose assets are shown in the grid.
            KeyCode::Char('u') => {
                self.open_file_picker();
                return false;
            }
            // `?` opens the help pane: every key in the app, grouped by where
            // it works.
            KeyCode::Char('?') => {
                self.help_open = true;
                return false;
            }
            // `[`/`]` move the divider between the two panes: `[` shrinks the
            // folder tree, `]` grows it. The bounds keep neither pane squeezed
            // out; the change is visible, so no status line is needed.
            KeyCode::Char('[') => {
                self.tree_percent = self.tree_percent.saturating_sub(TREE_RESIZE_STEP);
                self.tree_percent = self.tree_percent.max(MIN_TREE_PERCENT);
                return false;
            }
            KeyCode::Char(']') => {
                self.tree_percent = (self.tree_percent + TREE_RESIZE_STEP).min(MAX_TREE_PERCENT);
                return false;
            }
            _ => {}
        }

        match self.focus {
            Focus::Tree => self.handle_tree_key(key, cmd_tx),
            Focus::Assets => self.handle_assets_key(key),
        }
        false
    }

    /// Re-send the failed request: the failed listing if that is what failed,
    /// else a tree refresh. A refresh also retries a startup that never
    /// succeeded — the worker decides what a refresh means in its state.
    fn retry(&mut self, cmd_tx: &UnboundedSender<ApiCommand>) {
        match self.error.as_ref().map(|e| e.operation) {
            Some(ErrorOperation::ListingAssets) => {
                self.status = "Loading assets...".to_string();
                self.request_label = "Loading assets".to_string();
                // Re-list the folder that is open (None = the tenant root).
                let _ = cmd_tx.send(ApiCommand::ListAssets(self.assets_folder.flatten()));
            }
            Some(ErrorOperation::Searching) => {
                // The failed search runs again, query and all.
                let query = self.search_query.clone();
                self.run_search(query, cmd_tx);
            }
            Some(ErrorOperation::GeometricSearching) => {
                // The failed geometric search runs again, reference and
                // threshold and all.
                if let Some((asset_uuid, name, threshold)) = self.geo_reference.as_ref() {
                    let asset_uuid = *asset_uuid;
                    let name = name.clone();
                    let threshold = *threshold;
                    self.run_geometric(asset_uuid, name, threshold, cmd_tx);
                }
            }
            Some(ErrorOperation::Downloading) => {
                // The failed download runs again, asset and destination and all.
                if let Some((uuid, name, dest)) = self.last_download.clone() {
                    self.status = format!("Downloading {name}...");
                    self.request_label = "Downloading".to_string();
                    let _ = cmd_tx.send(ApiCommand::DownloadAsset { uuid, name, dest });
                }
            }
            Some(ErrorOperation::Uploading) => {
                // The failed upload runs again, file and folder and all.
                if let Some((file_path, folder_uuid)) = self.last_upload.clone() {
                    let file_name = file_path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.status = format!("Uploading {file_name}...");
                    self.request_label = "Uploading".to_string();
                    let _ = cmd_tx.send(ApiCommand::UploadAsset {
                        file_path,
                        folder_uuid,
                    });
                }
            }
            Some(op) if op.is_startup() => {
                self.status = "Connecting to Physna...".to_string();
                self.request_label = "Connecting".to_string();
                let _ = cmd_tx.send(ApiCommand::RefreshTree);
            }
            _ => {
                self.status = "Refreshing folder tree...".to_string();
                self.request_label = "Refreshing tree".to_string();
                let _ = cmd_tx.send(ApiCommand::RefreshTree);
            }
        }
        self.request_in_flight = true;
        self.error_overlay = false;
    }

    /// Open the details popup for the selected asset: the row under the cursor
    /// in the open search results window, else the asset under the cursor in
    /// the folder grid — whichever pane has focus, the folder grid's selection
    /// is on screen. Returns whether a popup opened.
    fn open_detail(&mut self) -> bool {
        let detail = if self.search_results {
            self.search_rows
                .get(self.search_cursor)
                .map(AssetDetail::from)
        } else {
            self.assets.get(self.asset_cursor).map(AssetDetail::from)
        };
        match detail {
            Some(detail) => {
                self.detail = Some(detail);
                true
            }
            None => {
                self.status = self.no_asset_status();
                false
            }
        }
    }

    /// The status line's explanation for `d`/`m` pressed with nothing under the
    /// cursor: the search window names its own rows, the folder view points at
    /// the folder grid.
    fn no_asset_status(&self) -> String {
        if self.search_results {
            "No match under the cursor".to_string()
        } else {
            "Select an asset in the folder grid first".to_string()
        }
    }

    /// Copy the open detail's fields to the system clipboard (`y`). The result
    /// is reported in the status line; the popup stays open either way.
    fn copy_detail(&mut self) {
        let Some(detail) = &self.detail else {
            return;
        };
        let text = detail.to_clipboard_text();
        let name = detail.name.clone();
        match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(text)) {
            Ok(()) => self.status = format!("Copied {name} to the clipboard"),
            Err(error) => self.status = format!("Copy failed: {error}"),
        }
    }

    /// Open the geometric threshold box for the selected asset — the row under
    /// the cursor in the open search results window, else the asset under the
    /// cursor in the folder grid (whichever pane has focus, the folder grid's
    /// selection is on screen). The box pre-fills the last search's threshold
    /// (80 the first time). Returns whether the box opened.
    fn open_geo_input(&mut self) -> bool {
        // The selected row's identifier and name, whichever grid is in play.
        let selected = if self.search_results {
            self.search_rows
                .get(self.search_cursor)
                .map(|row| (row.uuid.as_str(), row.name.as_str()))
        } else {
            self.assets
                .get(self.asset_cursor)
                .map(|row| (row.uuid.as_str(), row.name.as_str()))
        };
        let Some((uuid_text, name)) = selected else {
            self.status = self.no_asset_status();
            return false;
        };
        let Ok(asset_uuid) = Uuid::parse_str(uuid_text) else {
            return false;
        };
        // Pre-fill the last search's threshold; 80 is the CLI's own default.
        let threshold = self
            .geo_reference
            .as_ref()
            .map_or(80.0, |(_, _, threshold)| *threshold);
        self.geo_reference = Some((asset_uuid, name.to_string(), threshold));
        self.geo_input = true;
        // Display prints the shortest round-tripping form: 80.0 is "80",
        // 87.5 is "87.5".
        self.threshold_text = format!("{threshold}");
        true
    }

    /// Fold a key into the open geometric threshold box. Every printable
    /// character types; Enter runs the search when the threshold parses to a
    /// percentage from 0 to 100 (anything else says so and keeps the box
    /// open), Esc cancels, Ctrl-c quits. The box is modal: nothing underneath
    /// moves while it is open.
    fn handle_geo_input_key(
        &mut self,
        key: KeyEvent,
        cmd_tx: &UnboundedSender<ApiCommand>,
    ) -> bool {
        match key.code {
            KeyCode::Esc => {
                self.geo_input = false;
                self.threshold_text.clear();
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true;
                return true;
            }
            KeyCode::Enter => match self.threshold_text.trim().parse::<f64>() {
                Ok(threshold) if (0.0..=100.0).contains(&threshold) => {
                    self.geo_input = false;
                    self.threshold_text.clear();
                    if let Some((asset_uuid, name, _)) = self.geo_reference.as_ref() {
                        let asset_uuid = *asset_uuid;
                        let name = name.clone();
                        self.run_geometric(asset_uuid, name, threshold, cmd_tx);
                    }
                }
                _ => {
                    self.status = "Threshold must be a number from 0 to 100".to_string();
                }
            },
            KeyCode::Backspace | KeyCode::Delete => {
                self.threshold_text.pop();
            }
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.threshold_text.push(ch);
            }
            _ => {}
        }
        false
    }

    /// Open the environment picker (`E`): read the configured environments and
    /// show them, the active one under the cursor. The picker is modal over
    /// everything but the error overlay.
    fn open_picker(&mut self) {
        self.read_picker_envs();
        // The active environment starts under the cursor, when there is one.
        self.picker_env_cursor = self
            .picker_envs
            .iter()
            .position(|row| row.is_active)
            .unwrap_or(0);
        self.picker_stage = PickerStage::Environments;
        self.picker_env = None;
        self.picker_tenants.clear();
        self.picker_tenant_cursor = 0;
        self.picker_tenants_loading = false;
        self.picker_error = None;
        self.picker_remembered_tenant = None;
        // A dialog never survives a re-open: the picker starts on its lists.
        self.picker_dialog = None;
        self.picker_open = true;
    }

    /// Re-read the configured environments into [`Self::picker_envs`]. The
    /// caller positions the cursor; a configuration that cannot be read empties
    /// the list and says so in the status line.
    fn read_picker_envs(&mut self) {
        // The environments live in the configuration file; reading it here (a
        // small local file) keeps the picker's first stage off the network.
        match Configuration::load_default() {
            Ok(config) => {
                let active = config.get_active_environment();
                self.picker_envs = config
                    .list_environments()
                    .into_iter()
                    .map(|name| {
                        let is_active = active.as_deref() == Some(name.as_str());
                        let remembered_tenant = config
                            .get_environment_config(&name)
                            .and_then(|env| env.active_tenant_uuid);
                        PickerEnvRow {
                            is_active,
                            remembered_tenant,
                            name,
                        }
                    })
                    .collect();
            }
            Err(e) => {
                self.picker_envs = Vec::new();
                self.picker_env_cursor = 0;
                self.status = format!("Could not read the configuration: {e}");
            }
        }
    }

    /// Re-read the environments after an add or remove changed the
    /// configuration under the picker, keeping the picker's stage and tenant
    /// state. The cursor lands on `focus` when that environment is still
    /// listed, and is clamped otherwise.
    fn refresh_picker_envs(&mut self, focus: Option<&str>) {
        self.read_picker_envs();
        match focus.and_then(|name| self.picker_envs.iter().position(|row| row.name == name)) {
            Some(index) => self.picker_env_cursor = index,
            // Clamp the cursor to the last row (or 0 when the list is empty),
            // so a removed environment cannot leave it out of range.
            None => {
                self.picker_env_cursor = self
                    .picker_env_cursor
                    .min(self.picker_envs.len().saturating_sub(1));
            }
        }
    }

    /// Fold a key into the open environment picker. A dialog opened from the
    /// environment stage (the add wizard or the delete confirmation) is modal
    /// over the lists and takes the keys first. Otherwise stage one lists the
    /// configured environments; Enter fetches the settled environment's
    /// tenants. Stage two lists them; Enter switches to the settled tenant and
    /// reconnects. Esc goes back a stage (closing the picker from stage one),
    /// q/Ctrl-c quits.
    fn handle_picker_key(&mut self, key: KeyEvent, cmd_tx: &UnboundedSender<ApiCommand>) -> bool {
        // A dialog opened from the environment stage takes the keys until it
        // is answered; the picker's lists behind it stay frozen.
        if self.picker_dialog.is_some() {
            return self.handle_picker_dialog_key(key, cmd_tx);
        }
        match self.picker_stage {
            PickerStage::Environments => match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    if self.picker_env_cursor + 1 < self.picker_envs.len() {
                        self.picker_env_cursor += 1;
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.picker_env_cursor = self.picker_env_cursor.saturating_sub(1);
                }
                KeyCode::Enter | KeyCode::Char('l') => {
                    if let Some(row) = self.picker_envs.get(self.picker_env_cursor) {
                        self.fetch_picker_tenants(row.name.clone(), cmd_tx);
                    }
                }
                // `a` opens the step-by-step add-environment wizard.
                KeyCode::Char('a') => {
                    self.picker_dialog = Some(PickerDialog::Add(AddWizard::new()));
                }
                // `d` opens the delete confirmation for the environment under
                // the cursor. With nothing to delete the press is ignored.
                KeyCode::Char('d') => {
                    if let Some(row) = self.picker_envs.get(self.picker_env_cursor) {
                        self.picker_dialog = Some(PickerDialog::Delete(row.name.clone()));
                    }
                }
                KeyCode::Esc => {
                    self.picker_open = false;
                }
                KeyCode::Char('q') => {
                    self.should_quit = true;
                    return true;
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.should_quit = true;
                    return true;
                }
                _ => {}
            },
            PickerStage::Tenants => match key.code {
                // While the listing is in flight there is nothing to move
                // over: only Esc (back) and quit answer.
                KeyCode::Char('j') | KeyCode::Down
                    if !self.picker_tenants_loading
                        && self.picker_tenant_cursor + 1 < self.picker_tenants.len() =>
                {
                    self.picker_tenant_cursor += 1;
                }
                KeyCode::Char('k') | KeyCode::Up if !self.picker_tenants_loading => {
                    self.picker_tenant_cursor = self.picker_tenant_cursor.saturating_sub(1);
                }
                KeyCode::Enter if !self.picker_tenants_loading => {
                    if let (Some(env), Some(tenant)) = (
                        self.picker_env.clone(),
                        self.picker_tenants.get(self.picker_tenant_cursor).cloned(),
                    ) {
                        self.switch_to(env, &tenant, cmd_tx);
                    }
                }
                KeyCode::Esc => {
                    // Back to the environment stage.
                    self.picker_stage = PickerStage::Environments;
                    self.picker_env = None;
                    self.picker_tenants.clear();
                    self.picker_tenant_cursor = 0;
                    self.picker_tenants_loading = false;
                    self.picker_error = None;
                    self.picker_remembered_tenant = None;
                }
                KeyCode::Char('q') => {
                    self.should_quit = true;
                    return true;
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.should_quit = true;
                    return true;
                }
                _ => {}
            },
        }
        false
    }

    /// Ask the worker for the settled environment's tenants and show the
    /// picker's tenant stage (spinner and all). A result whose environment
    /// differs is discarded when it arrives, so a fast second pick cannot show
    /// the first environment's tenants.
    fn fetch_picker_tenants(&mut self, env: String, cmd_tx: &UnboundedSender<ApiCommand>) {
        // The tenant the environment remembers is what switching to it would
        // bring back; highlight it once the list arrives.
        self.picker_remembered_tenant = self
            .picker_envs
            .iter()
            .find(|row| row.name == env)
            .and_then(|row| row.remembered_tenant);
        self.picker_env = Some(env.clone());
        self.picker_stage = PickerStage::Tenants;
        self.picker_tenants.clear();
        self.picker_tenant_cursor = 0;
        self.picker_error = None;
        self.picker_tenants_loading = true;
        let _ = cmd_tx.send(ApiCommand::ListTenantsForEnv(env));
    }

    /// Switch to the settled tenant: write the selection to the configuration
    /// and reconnect. The picker closes; the header's spinner carries the wait.
    fn switch_to(&mut self, env: String, tenant: &TenantRow, cmd_tx: &UnboundedSender<ApiCommand>) {
        self.picker_open = false;
        self.status = format!("Switching to {env}...");
        self.request_in_flight = true;
        self.request_label = "Switching".to_string();
        let _ = cmd_tx.send(ApiCommand::SwitchTo {
            env,
            tenant_uuid: tenant.uuid,
            tenant_name: tenant.name.clone(),
            tenant_display: tenant.display.clone(),
        });
    }

    /// Open the theme picker (`t`): the built-in themes, the one the UI is
    /// wearing under the cursor. The picker is modal over everything but the
    /// error overlay.
    fn open_theme_picker(&mut self) {
        // The cursor starts on the theme the UI is wearing, when it is one of
        // the built-ins (it always is — the theme comes from this list).
        self.theme_picker_cursor = THEMES
            .iter()
            .position(|theme| theme.name == self.theme.name)
            .unwrap_or(0);
        // Remember what the UI was wearing, so Esc can put it back.
        self.theme_picker_original = self.theme;
        self.theme_picker_open = true;
    }

    /// Fold a key into the open theme picker. `j`/`k` and the arrows move the
    /// cursor, previewing the theme under it live; Enter keeps the previewed
    /// theme and remembers it; Esc puts the theme back; q/Ctrl-c quits. Every
    /// other key is ignored while the picker is open.
    fn handle_theme_picker_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                if self.theme_picker_cursor + 1 < THEMES.len() {
                    self.theme_picker_cursor += 1;
                    self.preview_theme();
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.theme_picker_cursor = self.theme_picker_cursor.saturating_sub(1);
                self.preview_theme();
            }
            KeyCode::Enter => {
                self.apply_theme();
                self.theme_picker_open = false;
            }
            KeyCode::Esc => {
                // The pick is abandoned: put the theme back.
                self.theme = self.theme_picker_original;
                self.theme_picker_open = false;
            }
            KeyCode::Char('q') => {
                self.should_quit = true;
                return true;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true;
                return true;
            }
            _ => {}
        }
        false
    }

    /// Wear the theme under the theme picker's cursor (the live preview).
    fn preview_theme(&mut self) {
        if let Some(theme) = THEMES.get(self.theme_picker_cursor) {
            self.theme = *theme;
        }
    }

    /// Keep the theme under the theme picker's cursor: wear it and remember it
    /// in the config. A config that cannot be written is said so in the status
    /// line — the theme is still worn for this run.
    fn apply_theme(&mut self) {
        self.preview_theme();
        let name = self.theme.name;
        match save_theme(name) {
            Ok(()) => self.status = format!("Theme: {name}"),
            Err(e) => self.status = format!("Could not remember the theme: {e}"),
        }
    }

    // ----- file picker (upload) and transfers (download / upload) -----

    /// Open the file picker (`u`): browse the local filesystem to choose a file
    /// to upload into the folder whose assets are shown in the grid. Uploads go
    /// into a folder, and the tenant root is not a folder the picker can name,
    /// so a folder must be open first — the status line says so otherwise.
    fn open_file_picker(&mut self) {
        if !matches!(self.assets_folder, Some(Some(_))) {
            self.status =
                "Open a folder first — uploads go into the folder shown in the grid.".to_string();
            return;
        }
        self.open_file_picker_in(crate::theme::load_download_dir());
    }

    /// Open the file picker browsing `dir`, reading its entries. A directory
    /// that cannot be read is shown as a failure in place of the list.
    fn open_file_picker_in(&mut self, dir: PathBuf) {
        let (entries, error) = match self.read_dir_entries(&dir) {
            Ok(entries) => (entries, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        self.file_picker = Some(FilePicker {
            dir,
            entries,
            cursor: 0,
            error,
        });
    }

    /// Fold a key into the open file picker. It quits on q/Ctrl-c, cancels on
    /// Esc, and otherwise walks the directory: j/k or the arrows move, PgUp/PgDn
    /// page, g/G jump to the top/bottom, h/←/Backspace go up, and Enter opens a
    /// folder or uploads the file under the cursor. While the directory could
    /// not be read, only the quit and cancel keys act.
    fn handle_file_picker_key(
        &mut self,
        key: KeyEvent,
        cmd_tx: &UnboundedSender<ApiCommand>,
    ) -> bool {
        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                return true;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true;
                return true;
            }
            KeyCode::Esc => {
                self.file_picker = None;
                return false;
            }
            _ => {}
        }
        // While the directory could not be read there is no list to walk.
        if self
            .file_picker
            .as_ref()
            .is_some_and(|picker| picker.error.is_some())
        {
            return false;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.file_picker_move(1),
            KeyCode::Char('k') | KeyCode::Up => self.file_picker_move(-1),
            KeyCode::PageDown => self.file_picker_page(1),
            KeyCode::PageUp => self.file_picker_page(-1),
            KeyCode::Char('g') => self.file_picker_goto(0),
            KeyCode::Char('G') => self.file_picker_goto(usize::MAX),
            KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace => self.file_picker_up(),
            KeyCode::Enter => self.file_picker_enter(cmd_tx),
            _ => {}
        }
        false
    }

    /// Move the file picker's cursor by `delta` rows, clamped to the list.
    fn file_picker_move(&mut self, delta: isize) {
        let Some(picker) = &mut self.file_picker else {
            return;
        };
        if picker.entries.is_empty() {
            return;
        }
        let last = picker.entries.len() - 1;
        picker.cursor = if delta >= 0 {
            (picker.cursor + delta as usize).min(last)
        } else {
            picker.cursor.saturating_sub(delta.unsigned_abs())
        };
    }

    /// Page the file picker's cursor by one screenful (the tree pane's height)
    /// in the direction of `delta`, clamped to the list.
    fn file_picker_page(&mut self, delta: isize) {
        let Some(picker) = &mut self.file_picker else {
            return;
        };
        if picker.entries.is_empty() {
            return;
        }
        let last = picker.entries.len() - 1;
        let step = self.page_size.max(1);
        picker.cursor = if delta >= 0 {
            (picker.cursor + step).min(last)
        } else {
            picker.cursor.saturating_sub(step)
        };
    }

    /// Jump the file picker's cursor to `index`, clamped to the list.
    /// `usize::MAX` is the last row (the `G` key).
    fn file_picker_goto(&mut self, index: usize) {
        let Some(picker) = &mut self.file_picker else {
            return;
        };
        if picker.entries.is_empty() {
            return;
        }
        picker.cursor = index.min(picker.entries.len() - 1);
    }

    /// Go up one level in the file picker. The cursor lands on the directory it
    /// came from, when that is in the listing, so the walk back up is visible.
    fn file_picker_up(&mut self) {
        let Some(picker) = &self.file_picker else {
            return;
        };
        let Some(parent) = picker.dir.parent() else {
            return;
        };
        if parent == picker.dir {
            // Already at the filesystem root: there is no level above.
            return;
        }
        let came_from = picker
            .dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let dir = parent.to_path_buf();
        // The borrow of the picker ends here; read the parent and replace it.
        let (entries, cursor, error) = match self.read_dir_entries(&dir) {
            Ok(entries) => {
                let cursor = came_from
                    .as_ref()
                    .and_then(|name| {
                        entries.iter().position(|entry| {
                            entry.is_dir && !entry.is_parent && entry.name == *name
                        })
                    })
                    .unwrap_or(0);
                (entries, cursor, None)
            }
            Err(error) => (Vec::new(), 0, Some(error)),
        };
        self.file_picker = Some(FilePicker {
            dir,
            entries,
            cursor,
            error,
        });
    }

    /// Enter acts on the row under the cursor: `..` goes up, a folder is opened,
    /// and a file is uploaded.
    fn file_picker_enter(&mut self, cmd_tx: &UnboundedSender<ApiCommand>) {
        let Some(entry) = self
            .file_picker
            .as_ref()
            .and_then(|picker| picker.entries.get(picker.cursor))
            .cloned()
        else {
            return;
        };
        if entry.is_parent {
            self.file_picker_up();
            return;
        }
        let Some(dir) = self.file_picker.as_ref().map(|picker| picker.dir.clone()) else {
            return;
        };
        let path = dir.join(&entry.name);
        if entry.is_dir {
            self.open_file_picker_in(path);
        } else {
            self.submit_upload(path, cmd_tx);
        }
    }

    /// Upload `file_path` into the folder whose assets are shown. A file whose
    /// name is already an asset in that folder is refused — the TUI does not
    /// replace existing assets — and the picker stays open so another file can
    /// be chosen. The request is remembered so `r` can retry it.
    fn submit_upload(&mut self, file_path: PathBuf, cmd_tx: &UnboundedSender<ApiCommand>) {
        let Some(Some(folder_uuid)) = self.assets_folder else {
            // The picker only opens with a folder open; refuse rather than guess
            // if that has somehow changed.
            self.file_picker = None;
            self.status =
                "Open a folder first — uploads go into the folder shown in the grid.".to_string();
            return;
        };
        let file_name = file_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if self.assets.iter().any(|asset| asset.name == file_name) {
            // Refuse to replace an existing asset: keep the picker open.
            self.status = format!("An asset named {file_name} already exists in this folder.");
            return;
        }
        self.last_upload = Some((file_path.clone(), folder_uuid));
        self.file_picker = None;
        self.status = format!("Uploading {file_name}...");
        self.request_in_flight = true;
        self.request_label = "Uploading".to_string();
        let _ = cmd_tx.send(ApiCommand::UploadAsset {
            file_path,
            folder_uuid,
        });
    }

    /// Download the selected asset — the row under the cursor in the open search
    /// results window, else the asset under the cursor in the folder grid (the
    /// same context as `d`/`m`) — to the download directory under a name that
    /// does not overwrite an existing file. The request is remembered so `r` can
    /// retry it.
    fn start_download(&mut self, cmd_tx: &UnboundedSender<ApiCommand>) {
        let selected = if self.search_results {
            self.search_rows
                .get(self.search_cursor)
                .map(|row| (row.uuid.as_str(), row.name.as_str()))
        } else {
            self.assets
                .get(self.asset_cursor)
                .map(|row| (row.uuid.as_str(), row.name.as_str()))
        };
        let Some((uuid, name)) = selected else {
            self.status = self.no_asset_status();
            return;
        };
        let uuid = uuid.to_string();
        let name = name.to_string();
        let dest = unique_dest(&crate::theme::load_download_dir(), &name);
        self.last_download = Some((uuid.clone(), name.clone(), dest.clone()));
        self.status = format!("Downloading {name}...");
        self.request_in_flight = true;
        self.request_label = "Downloading".to_string();
        let _ = cmd_tx.send(ApiCommand::DownloadAsset { uuid, name, dest });
    }

    /// Read `dir` into the picker's entries: `..` first (when not at the
    /// filesystem root), then folders, then files, each alphabetically. A
    /// directory that cannot be read is an error message, shown in place of the
    /// list.
    fn read_dir_entries(&self, dir: &Path) -> Result<Vec<FileEntry>, String> {
        let mut entries = Vec::new();
        if let Some(parent) = dir.parent()
            && parent != dir
        {
            entries.push(FileEntry {
                name: "..".to_string(),
                is_dir: true,
                is_parent: true,
            });
        }
        let read =
            std::fs::read_dir(dir).map_err(|e| format!("Could not read {}: {e}", dir.display()))?;
        let mut folders: Vec<String> = Vec::new();
        let mut files: Vec<String> = Vec::new();
        for entry in read {
            let entry = entry.map_err(|e| format!("Could not read {}: {e}", dir.display()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == "." || name == ".." {
                continue;
            }
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            if is_dir {
                folders.push(name);
            } else {
                files.push(name);
            }
        }
        folders.sort_by_key(|a| a.to_lowercase());
        files.sort_by_key(|a| a.to_lowercase());
        entries.extend(folders.into_iter().map(|name| FileEntry {
            name,
            is_dir: true,
            is_parent: false,
        }));
        entries.extend(files.into_iter().map(|name| FileEntry {
            name,
            is_dir: false,
            is_parent: false,
        }));
        Ok(entries)
    }

    /// Fold a key into the dialog opened from the picker's environment stage:
    /// the add wizard (`a`) or the delete confirmation (`d`). Ctrl-c quits from
    /// either. The wizard walks its fields (every key types, Enter validates
    /// and advances — submitting on the last field — and Esc steps back,
    /// closing the wizard from the first field); the delete confirmation
    /// deletes on `y` and cancels on Esc.
    fn handle_picker_dialog_key(
        &mut self,
        key: KeyEvent,
        cmd_tx: &UnboundedSender<ApiCommand>,
    ) -> bool {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.should_quit = true;
            return true;
        }
        // The dialog is taken so the handlers below can act on it and put it
        // back (or leave it closed) without borrowing through the match.
        match self.picker_dialog.take() {
            Some(PickerDialog::Add(wizard)) => match self.step_add_wizard(wizard, key) {
                AddWizardStep::Stay(wizard) => {
                    self.picker_dialog = Some(PickerDialog::Add(wizard));
                }
                AddWizardStep::Submit(wizard) => {
                    self.submit_add_environment(wizard, cmd_tx);
                }
                AddWizardStep::Cancel => {}
            },
            Some(PickerDialog::Delete(name)) => match key.code {
                KeyCode::Char('y') => self.confirm_delete_environment(name, cmd_tx),
                KeyCode::Esc => {}
                // Any other key keeps the confirmation open.
                _ => self.picker_dialog = Some(PickerDialog::Delete(name)),
            },
            None => {}
        }
        false
    }

    /// Step the add wizard with a keypress: every printable character types into
    /// the current field, Backspace deletes, Enter validates and advances
    /// (submitting on the last field), and Esc steps back (closing the wizard
    /// from the first field). The name is validated — non-empty and not taken;
    /// a validation message replaces the field until the next keypress.
    fn step_add_wizard(&mut self, mut wizard: AddWizard, key: KeyEvent) -> AddWizardStep {
        // Every keypress starts fresh: a stale validation message would sit
        // beside text the user has already changed.
        wizard.error = None;
        match key.code {
            KeyCode::Esc => {
                match wizard.step {
                    AddStep::Name => return AddWizardStep::Cancel,
                    AddStep::ApiUrl => wizard.step = AddStep::Name,
                    AddStep::UiUrl => wizard.step = AddStep::ApiUrl,
                    AddStep::AuthUrl => wizard.step = AddStep::UiUrl,
                }
                AddWizardStep::Stay(wizard)
            }
            KeyCode::Enter => match wizard.step {
                AddStep::Name => {
                    let name = wizard.name.trim();
                    if name.is_empty() {
                        wizard.error = Some("The name cannot be empty.".to_string());
                    } else if self.picker_envs.iter().any(|row| row.name == name) {
                        wizard.error =
                            Some(format!("An environment named '{name}' already exists."));
                    } else {
                        wizard.step = AddStep::ApiUrl;
                    }
                    AddWizardStep::Stay(wizard)
                }
                AddStep::ApiUrl => {
                    wizard.step = AddStep::UiUrl;
                    AddWizardStep::Stay(wizard)
                }
                AddStep::UiUrl => {
                    wizard.step = AddStep::AuthUrl;
                    AddWizardStep::Stay(wizard)
                }
                AddStep::AuthUrl => AddWizardStep::Submit(wizard),
            },
            KeyCode::Backspace => {
                wizard.current_field().pop();
                AddWizardStep::Stay(wizard)
            }
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                wizard.current_field().push(ch);
                AddWizardStep::Stay(wizard)
            }
            _ => AddWizardStep::Stay(wizard),
        }
    }

    /// Send the add wizard's fields to the worker. The name is trimmed; an
    /// empty URL falls back to PCLI2's default, so no field is ever empty on
    /// disk. The picker stays open; the response refreshes its list and puts
    /// the new environment under the cursor.
    fn submit_add_environment(&mut self, wizard: AddWizard, cmd_tx: &UnboundedSender<ApiCommand>) {
        let name = wizard.name.trim().to_string();
        let api_base_url = url_or_default(wizard.api_base_url.trim(), default_api_base_url());
        let ui_base_url = url_or_default(wizard.ui_base_url.trim(), default_ui_base_url());
        let auth_base_url = url_or_default(wizard.auth_base_url.trim(), default_auth_base_url());
        self.status = format!("Adding environment {name}...");
        self.request_in_flight = true;
        self.request_label = "Adding environment".to_string();
        let _ = cmd_tx.send(ApiCommand::AddEnvironment {
            name: name.clone(),
            api_base_url,
            ui_base_url,
            auth_base_url,
        });
    }

    /// Send the delete for the confirmed environment. The picker stays open;
    /// the response refreshes its list, and removing the active environment
    /// asks the worker to reconnect (the selection is cleared on disk).
    fn confirm_delete_environment(&mut self, name: String, cmd_tx: &UnboundedSender<ApiCommand>) {
        self.status = format!("Removing environment {name}...");
        self.request_in_flight = true;
        self.request_label = "Removing environment".to_string();
        let _ = cmd_tx.send(ApiCommand::RemoveEnvironment(name));
    }

    /// Fold a key into the open sign-in modal. Ctrl-c quits from it; while a
    /// sign-in is in flight every other key is ignored (the answer arrives as
    /// [`UiMsg::SignedIn`] or [`UiMsg::SignInFailed`]). Otherwise every
    /// printable character types into the field being typed, Backspace
    /// deletes, Enter validates and advances (signing in on the last field),
    /// and Esc steps back (closing the modal from the first field).
    fn handle_sign_in_key(&mut self, key: KeyEvent, cmd_tx: &UnboundedSender<ApiCommand>) -> bool {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.should_quit = true;
            return true;
        }
        let Some(mut modal) = self.sign_in.take() else {
            return false;
        };
        if modal.submitting {
            self.sign_in = Some(modal);
            return false;
        }
        // Every keypress starts fresh: a failed attempt's message would sit
        // beside text the user has already changed.
        modal.error = None;
        match key.code {
            KeyCode::Esc => match modal.step {
                SignInStep::ClientId => {
                    // Cancelled: the modal closes. What opened it stays as
                    // it was — the picker behind it, or the view with its
                    // failure still in state.
                }
                SignInStep::ClientSecret => {
                    modal.step = SignInStep::ClientId;
                    self.sign_in = Some(modal);
                }
            },
            KeyCode::Enter => {
                if modal.current_field().trim().is_empty() {
                    modal.error = Some(match modal.step {
                        SignInStep::ClientId => "The client id cannot be empty.".to_string(),
                        SignInStep::ClientSecret => {
                            "The client secret cannot be empty.".to_string()
                        }
                    });
                    self.sign_in = Some(modal);
                } else {
                    match modal.step {
                        SignInStep::ClientId => {
                            modal.step = SignInStep::ClientSecret;
                            self.sign_in = Some(modal);
                        }
                        SignInStep::ClientSecret => {
                            // The fields leave with the command; clone them
                            // before the modal moves into the state.
                            let command = ApiCommand::SignIn {
                                client_id: modal.client_id.clone(),
                                client_secret: modal.client_secret.clone(),
                                env: modal.env.clone(),
                            };
                            modal.submitting = true;
                            self.sign_in = Some(modal);
                            self.status = "Signing in...".to_string();
                            self.request_in_flight = true;
                            self.request_label = "Signing in".to_string();
                            let _ = cmd_tx.send(command);
                        }
                    }
                }
            }
            KeyCode::Backspace => {
                modal.current_field().pop();
                self.sign_in = Some(modal);
            }
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                modal.current_field().push(ch);
                self.sign_in = Some(modal);
            }
            _ => {
                self.sign_in = Some(modal);
            }
        }
        false
    }

    /// Fold a key into the open help pane: `?` or Esc closes it, q/Ctrl-c
    /// quit. The pane is compact enough to show every key at once, so it does
    /// not scroll — nothing underneath moves while it is open.
    fn handle_help_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc | KeyCode::Char('?') => {
                self.help_open = false;
            }
            KeyCode::Char('q') => {
                self.should_quit = true;
                return true;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true;
                return true;
            }
            _ => {}
        }
        false
    }

    /// Run a geometric search: open the results window (spinner and all),
    /// remember the reference, and ask the worker. A result whose reference
    /// differs is discarded when it arrives, so a fast second search cannot
    /// show the first search's matches.
    fn run_geometric(
        &mut self,
        asset_uuid: Uuid,
        name: String,
        threshold: f64,
        cmd_tx: &UnboundedSender<ApiCommand>,
    ) {
        self.geo_reference = Some((asset_uuid, name, threshold));
        self.search_geometric = true;
        self.search_results = true;
        self.search_rows.clear();
        self.search_cursor = 0;
        self.search_h_scroll = 0;
        // Each run starts in the API's own order (similarity here); the sort
        // is a view of the results on screen, not a standing preference.
        self.search_sort = None;
        self.search_sort_desc = false;
        // Geometric results are not cut short by a limit: the worker pages
        // through everything the endpoint has.
        self.search_truncated = false;
        self.search_loading = true;
        self.status = "Searching for similar parts...".to_string();
        self.request_in_flight = true;
        self.request_label = "Geometric search".to_string();
        let _ = cmd_tx.send(ApiCommand::GeometricSearch {
            asset_uuid,
            threshold,
        });
    }

    /// Fold a key into the open search input box. Every printable character
    /// types; Enter runs the search, Esc cancels, Ctrl-c quits. The box is
    /// modal: nothing underneath moves while it is open.
    fn handle_search_input_key(
        &mut self,
        key: KeyEvent,
        cmd_tx: &UnboundedSender<ApiCommand>,
    ) -> bool {
        match key.code {
            KeyCode::Esc => {
                self.search_input = false;
                self.search_text.clear();
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true;
                return true;
            }
            KeyCode::Enter => {
                self.search_input = false;
                let query = self.search_text.trim().to_string();
                self.search_text.clear();
                // An empty query searches nothing: the box just closes.
                if !query.is_empty() {
                    self.run_search(query, cmd_tx);
                }
            }
            KeyCode::Backspace | KeyCode::Delete => {
                self.search_text.pop();
            }
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.search_text.push(ch);
            }
            _ => {}
        }
        false
    }

    /// Run a search: open the results window (spinner and all), remember the
    /// query, and ask the worker. A result whose echoed query differs is
    /// discarded when it arrives, so a fast second search cannot show the
    /// first search's matches.
    fn run_search(&mut self, query: String, cmd_tx: &UnboundedSender<ApiCommand>) {
        self.search_query = query;
        // A text search replaces whatever the window showed: geometric or
        // text.
        self.search_geometric = false;
        self.search_results = true;
        self.search_rows.clear();
        self.search_cursor = 0;
        self.search_h_scroll = 0;
        // Each run starts in the API's own order (relevance here); the sort
        // is a view of the results on screen, not a standing preference.
        self.search_sort = None;
        self.search_sort_desc = false;
        self.search_truncated = false;
        self.search_loading = true;
        self.status = "Searching...".to_string();
        self.request_in_flight = true;
        self.request_label = "Searching".to_string();
        let _ = cmd_tx.send(ApiCommand::Search {
            query: self.search_query.clone(),
        });
    }

    /// Fold a key into the open search results window: navigation, horizontal
    /// scroll, `s`/`S` to sort the results, `r` to run the window's search
    /// again, `d` to open the details popup, `m` to search for parts similar to
    /// the row under the cursor, `e` to reopen the error overlay, Esc to close
    /// the window, q/Ctrl-c to quit.
    fn handle_search_results_key(
        &mut self,
        key: KeyEvent,
        cmd_tx: &UnboundedSender<ApiCommand>,
    ) -> bool {
        match key.code {
            KeyCode::Esc => {
                self.search_results = false;
            }
            KeyCode::Char('q') => {
                self.should_quit = true;
                return true;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true;
                return true;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if self.search_cursor + 1 < self.search_rows.len() {
                    self.search_cursor += 1;
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.search_cursor = self.search_cursor.saturating_sub(1);
            }
            KeyCode::PageDown => {
                let last = self.search_rows.len().saturating_sub(1);
                self.search_cursor = (self.search_cursor + self.page_size).min(last);
            }
            KeyCode::PageUp => {
                self.search_cursor = self.search_cursor.saturating_sub(self.page_size);
            }
            KeyCode::Char('g') => self.search_cursor = 0,
            KeyCode::Char('G') => {
                self.search_cursor = self.search_rows.len().saturating_sub(1);
            }
            // Horizontal scroll of the grid when its columns do not all fit.
            KeyCode::Left => self.scroll_search_h(-i32::from(H_SCROLL_STEP)),
            KeyCode::Right => self.scroll_search_h(i32::from(H_SCROLL_STEP)),
            // `s` cycles the sort column and `S` reverses the direction — the
            // same keys and language as the folder grid. The first press
            // sorts by Name; until then the results are in the API's own
            // order (relevance / similarity), unmarked.
            KeyCode::Char('s') => {
                let cycle: &[SortColumn] = if self.search_geometric {
                    &SortColumn::SEARCH_GEO
                } else {
                    &SortColumn::SEARCH
                };
                self.search_sort = Some(
                    self.search_sort
                        .map_or(cycle[0], |column| column.next_in(cycle)),
                );
                self.sort_search_rows();
            }
            KeyCode::Char('S') => {
                self.search_sort_desc = !self.search_sort_desc;
                if self.search_sort.is_none() {
                    // Reversing an unsorted list starts the sort at Name,
                    // descending — the same first column `s` would pick.
                    self.search_sort = Some(SortColumn::Name);
                }
                self.sort_search_rows();
            }
            // `r` runs the window's search again — the same "refresh"
            // language as the folder view: the geometric search re-runs with
            // its reference and threshold, the text search with its query.
            KeyCode::Char('r') => {
                if self.search_geometric {
                    if let Some((asset_uuid, name, threshold)) = self.geo_reference.as_ref() {
                        let asset_uuid = *asset_uuid;
                        let name = name.clone();
                        let threshold = *threshold;
                        self.run_geometric(asset_uuid, name, threshold, cmd_tx);
                    }
                } else {
                    let query = self.search_query.clone();
                    self.run_search(query, cmd_tx);
                }
            }
            // The header chip's "e to view": reopen the overlay for the last
            // failure even from inside the window.
            KeyCode::Char('e') if self.error.is_some() => {
                self.error_overlay = true;
            }
            // `d` opens the details popup for the row under the cursor, on
            // top of the window.
            KeyCode::Char('d') => {
                self.open_detail();
            }
            // `m` opens the geometric threshold box for the row under the
            // cursor: find parts similar to the selected match.
            KeyCode::Char('m') => {
                self.open_geo_input();
            }
            // `o` downloads the match under the cursor — the same asset context
            // as `d`/`m`.
            KeyCode::Char('o') => {
                self.start_download(cmd_tx);
            }
            // `?` opens the help pane on top of the window.
            KeyCode::Char('?') => {
                self.help_open = true;
            }
            _ => {}
        }
        false
    }

    fn handle_tree_key(&mut self, key: KeyEvent, cmd_tx: &UnboundedSender<ApiCommand>) {
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                if self.cursor + 1 < self.rows.len() {
                    self.cursor += 1;
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.cursor = self.cursor.saturating_sub(1);
            }
            KeyCode::PageDown => {
                let last = self.rows.len().saturating_sub(1);
                self.cursor = (self.cursor + self.page_size).min(last);
            }
            KeyCode::PageUp => {
                self.cursor = self.cursor.saturating_sub(self.page_size);
            }
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Enter => self.open_folder(cmd_tx),
            KeyCode::Char('h') | KeyCode::Left => self.collapse_folder(),
            // Shift+Tab walks the panes in reverse; with two panes that is the
            // same toggle as Tab.
            KeyCode::Tab | KeyCode::BackTab => self.focus = Focus::Assets,
            KeyCode::Char('g') => self.cursor = 0,
            KeyCode::Char('G') => self.cursor = self.rows.len().saturating_sub(1),
            _ => {}
        }
    }

    fn handle_assets_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                if self.asset_cursor + 1 < self.assets.len() {
                    self.asset_cursor += 1;
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.asset_cursor = self.asset_cursor.saturating_sub(1);
            }
            KeyCode::PageDown => {
                let last = self.assets.len().saturating_sub(1);
                self.asset_cursor = (self.asset_cursor + self.page_size).min(last);
            }
            KeyCode::PageUp => {
                self.asset_cursor = self.asset_cursor.saturating_sub(self.page_size);
            }
            KeyCode::Tab | KeyCode::BackTab => self.focus = Focus::Tree,
            // Horizontal scroll of the grid when its columns do not all fit.
            KeyCode::Left => self.scroll_assets_h(-i32::from(H_SCROLL_STEP)),
            KeyCode::Right => self.scroll_assets_h(i32::from(H_SCROLL_STEP)),
            KeyCode::Char('s') => {
                self.sort_column = self.sort_column.next();
                self.sort_assets();
            }
            KeyCode::Char('S') => {
                self.sort_desc = !self.sort_desc;
                self.sort_assets();
            }
            KeyCode::Char('g') => self.asset_cursor = 0,
            KeyCode::Char('G') => self.asset_cursor = self.assets.len().saturating_sub(1),
            _ => {}
        }
    }

    /// Expand the folder under the cursor (if it has subfolders) and make it the
    /// active folder, loading its assets.
    fn open_folder(&mut self, cmd_tx: &UnboundedSender<ApiCommand>) {
        self.expand_folder();
        self.load_folder_assets(cmd_tx);
    }

    /// Expand the folder under the cursor, if it has subfolders to show.
    fn expand_folder(&mut self) {
        let Some(row) = self.rows.get(self.cursor) else {
            return;
        };
        let needs_expand = row.has_children && !row.expanded;
        if let Some(uuid) = row.uuid.filter(|_| needs_expand) {
            self.expanded.insert(uuid);
            self.rebuild_rows();
            self.clamp_cursor();
        }
    }

    /// Show the assets of the folder under the cursor, for a mouse click. A
    /// folder that is already shown (or loading) is left alone, so clicking it
    /// again does not clear and reload the grid; `Enter` still does. A listing
    /// that failed is tried again.
    fn show_folder_assets(&mut self, cmd_tx: &UnboundedSender<ApiCommand>) {
        let Some(row) = self.rows.get(self.cursor) else {
            return;
        };
        if self.assets_folder != Some(row.uuid) || self.assets_load_failed() {
            self.load_folder_assets(cmd_tx);
        }
    }

    /// Make the folder under the cursor the active one and request its assets.
    fn load_folder_assets(&mut self, cmd_tx: &UnboundedSender<ApiCommand>) {
        let Some(row) = self.rows.get(self.cursor) else {
            return;
        };
        let uuid = row.uuid;
        self.assets_folder = Some(uuid);
        self.assets_loading = true;
        self.assets.clear();
        self.asset_cursor = 0;
        self.asset_h_scroll = 0;
        self.status = "Loading assets...".to_string();
        self.request_in_flight = true;
        self.request_label = "Loading assets".to_string();
        let _ = cmd_tx.send(ApiCommand::ListAssets(uuid));
    }

    /// Collapse the folder under the cursor, if it is expanded.
    fn collapse_folder(&mut self) {
        let Some(row) = self.rows.get(self.cursor) else {
            return;
        };
        // The synthetic root is always expanded and has no UUID to collapse.
        let Some(uuid) = row.uuid else {
            return;
        };
        if !row.expanded || !self.expanded.remove(&uuid) {
            return;
        }
        self.rebuild_rows();
        self.clamp_cursor();
    }

    // ----- message handling -----

    /// Fold an API result into the state. Returns a follow-up command to send
    /// (an upload refreshes the folder it landed in), or `None` when the result
    /// needs no follow-up.
    pub fn handle_msg(&mut self, msg: UiMsg) -> Option<ApiCommand> {
        match msg {
            UiMsg::InitOk { tenant_name, env } => {
                self.tenant_name = Some(tenant_name);
                self.env = Some(env);
                // A startup that reached this point is healthy: whatever it
                // failed at before, the failure is over.
                self.error = None;
                self.error_overlay = false;
                // This is also where a switch lands: clear the previous
                // session's selection, search, and popups so the new tenant
                // starts clean. On the first startup it is a no-op.
                self.reset_session_view();
                self.status = "Connected".to_string();
            }
            UiMsg::TreeLoaded { hierarchy } => {
                self.hierarchy = Some(hierarchy);
                self.rebuild_rows();
                self.loading = false;
                self.request_in_flight = false;
                // A tree (or startup) failure is cleared by a tree that
                // arrives; an asset-listing failure is unrelated and stays.
                if !self.assets_load_failed() {
                    self.error = None;
                    self.error_overlay = false;
                }
                self.status = format!("{} top-level folders", self.count_roots());
            }
            UiMsg::AssetsLoaded { folder, rows } => {
                // Discard a result that no longer matches the selected folder.
                if self.assets_folder == Some(folder) {
                    self.assets = rows;
                    self.sort_assets();
                    self.assets_loading = false;
                    self.asset_cursor = 0;
                    self.asset_h_scroll = 0;
                    self.request_in_flight = false;
                    // A listing failure is cleared by a listing that arrives.
                    if self.assets_load_failed() {
                        self.error = None;
                        self.error_overlay = false;
                    }
                    self.status = format!("{} assets", self.assets.len());
                }
            }
            UiMsg::SearchResults {
                query,
                rows,
                truncated,
            } => {
                // Discard a result that no longer matches the query on screen
                // — or one that arrives while the window shows geometric
                // matches (a text search that was already in flight when `m`
                // took over the window).
                if query == self.search_query && !self.search_geometric {
                    self.search_rows = rows;
                    // The results arrive in the API's order; a sort pressed
                    // while the request was in flight applies here (and a
                    // `None` sort leaves the relevance order alone).
                    self.sort_search_rows();
                    self.search_truncated = truncated;
                    self.search_loading = false;
                    self.search_cursor = 0;
                    self.search_h_scroll = 0;
                    self.request_in_flight = false;
                    // A search failure is cleared by a search that arrives.
                    if self.search_load_failed() {
                        self.error = None;
                        self.error_overlay = false;
                    }
                    self.status = format!("{} matches", self.search_rows.len());
                }
            }
            UiMsg::GeometricResults {
                asset_uuid,
                threshold,
                rows,
            } => {
                // Discard a result that no longer matches the reference on
                // screen (a fast second geometric search cannot show the
                // first search's matches).
                if self
                    .geo_reference
                    .as_ref()
                    .is_some_and(|(uuid, _, t)| *uuid == asset_uuid && *t == threshold)
                {
                    self.search_rows = rows;
                    // The results arrive in the API's order (similarity); a
                    // sort pressed while the request was in flight applies
                    // here (and a `None` sort leaves that order alone).
                    self.sort_search_rows();
                    self.search_truncated = false;
                    self.search_loading = false;
                    self.search_cursor = 0;
                    self.search_h_scroll = 0;
                    self.request_in_flight = false;
                    // A geometric failure is cleared by a geometric search
                    // that arrives.
                    if self.search_load_failed() {
                        self.error = None;
                        self.error_overlay = false;
                    }
                    self.status = format!("{} similar parts", self.search_rows.len());
                }
            }
            UiMsg::Error { operation, message } => {
                self.error = Some(ErrorInfo { operation, message });
                // The overlay opens by itself and takes the keys until it is
                // dismissed; the request that failed is no longer in flight.
                self.error_overlay = true;
                self.loading = false;
                self.assets_loading = false;
                self.search_loading = false;
                self.request_in_flight = false;
            }
            UiMsg::TenantsForEnv { env, tenants } => {
                // Discard a result that no longer matches the environment on
                // screen — or one that arrives after the picker has moved on.
                if self.picker_open
                    && self.picker_stage == PickerStage::Tenants
                    && self.picker_env.as_deref() == Some(env.as_str())
                {
                    self.picker_tenants = tenants;
                    self.picker_tenants_loading = false;
                    // The tenant the environment remembers starts under the
                    // cursor, when it is in the list.
                    self.picker_tenant_cursor = self
                        .picker_tenants
                        .iter()
                        .position(|tenant| Some(tenant.uuid) == self.picker_remembered_tenant)
                        .unwrap_or(0);
                }
            }
            UiMsg::TenantsForEnvFailed { env, message } => {
                // The failure shows in place of the list rather than as an
                // error overlay on top of the picker.
                if self.picker_open
                    && self.picker_stage == PickerStage::Tenants
                    && self.picker_env.as_deref() == Some(env.as_str())
                {
                    self.picker_tenants_loading = false;
                    self.picker_error = Some(message);
                }
            }
            UiMsg::NeedTenant => {
                // No tenant to connect to: open the picker so one can be
                // chosen right away, instead of an error to retry past.
                self.open_picker();
                self.status = "No tenant selected — pick an environment and tenant.".to_string();
            }
            UiMsg::EnvironmentAdded { name } => {
                // The new environment is in the configuration: refresh the
                // picker's list and put it under the cursor. The picker stays
                // as it is; switching to the new environment is a deliberate
                // Enter, so adding never changes the active selection.
                self.refresh_picker_envs(Some(name.as_str()));
                self.request_in_flight = false;
                self.status = format!("Added environment {name}.");
            }
            UiMsg::EnvironmentRemoved { name, was_active } => {
                // The environment is gone: refresh the picker's list. When it
                // was the active one the worker cleared the selection and is
                // reconnecting — the picker opens again when no tenant is left
                // to connect to — so the status says what to do next.
                self.refresh_picker_envs(None);
                self.request_in_flight = false;
                if was_active {
                    self.status = format!(
                        "Removed environment {name} — pick an environment and tenant to continue."
                    );
                } else {
                    self.status = format!("Removed environment {name}.");
                }
            }
            UiMsg::Downloaded { name, dest, bytes } => {
                self.request_in_flight = false;
                // A download failure is cleared by a download that arrives.
                if matches!(
                    self.error.as_ref().map(|e| e.operation),
                    Some(ErrorOperation::Downloading)
                ) {
                    self.error = None;
                    self.error_overlay = false;
                }
                self.status = format!(
                    "Downloaded {} ({}) to {}",
                    name,
                    format_bytes(bytes),
                    dest.display()
                );
            }
            UiMsg::Uploaded {
                folder,
                name,
                asset_path,
            } => {
                // Discard a result that no longer matches the open folder.
                if self.assets_folder == Some(folder) {
                    self.request_in_flight = false;
                    // An upload failure is cleared by an upload that arrives.
                    if matches!(
                        self.error.as_ref().map(|e| e.operation),
                        Some(ErrorOperation::Uploading)
                    ) {
                        self.error = None;
                        self.error_overlay = false;
                    }
                    self.status = format!("Uploaded {name} to {asset_path}");
                    // Refresh this folder's listing so the new asset appears.
                    return Some(ApiCommand::ListAssets(folder));
                }
            }
            UiMsg::SignInRequired { reason, env } => {
                // The worker could not build a client: the credentials are
                // missing or were refused. The sign-in modal is the remedy, so
                // it opens by itself rather than raising an error to retry
                // past. Nothing is in flight — the worker waits for the user.
                self.loading = false;
                self.assets_loading = false;
                self.search_loading = false;
                self.request_in_flight = false;
                self.sign_in = Some(SignIn::new(Some(env), Some(reason)));
                self.status = "Sign in to connect.".to_string();
            }
            UiMsg::TenantListNeedsSignIn { env } => {
                // The picker's tenant listing found no stored credentials for
                // `env`. The picker stops its spinner and says why (so a
                // cancelled modal leaves it readable); the sign-in modal opens
                // over the lists as the remedy.
                if self.picker_open
                    && self.picker_stage == PickerStage::Tenants
                    && self.picker_env.as_deref() == Some(env.as_str())
                {
                    self.picker_tenants_loading = false;
                    self.picker_error = Some(format!("Not signed in to '{env}'."));
                }
                self.sign_in = Some(SignIn::new(Some(env), None));
            }
            UiMsg::SignedIn { env } => {
                // The credentials are stored and the worker is reconnecting
                // with them. The modal closes; the header's spinner carries the
                // wait. A picker that opened the modal is closed too: the
                // reconnect rebuilds the session, and its stale tenant listing
                // would otherwise sit on screen.
                self.sign_in = None;
                self.picker_open = false;
                self.request_in_flight = true;
                self.request_label = "Connecting".to_string();
                self.status = format!("Signed in to {env} — connecting...");
            }
            UiMsg::SignInFailed { message } => {
                // The modal stays open with the message in place of the
                // explanation; the next keypress clears it again.
                self.request_in_flight = false;
                if let Some(modal) = self.sign_in.as_mut() {
                    modal.submitting = false;
                    modal.error = Some(message);
                }
            }
        }
        None
    }

    // ----- internals -----

    fn count_roots(&self) -> usize {
        self.hierarchy
            .as_ref()
            .map(|h| h.root_uuids.len())
            .unwrap_or(0)
    }

    fn clamp_cursor(&mut self) {
        if self.cursor >= self.rows.len() {
            self.cursor = self.rows.len().saturating_sub(1);
        }
    }

    /// Clear everything tied to the session or a search: the folder selection,
    /// the asset grid, the search surfaces, and the popups. A switch
    /// reconnects with a fresh tenant, so none of it carries over; the tree
    /// itself arrives with [`UiMsg::TreeLoaded`].
    fn reset_session_view(&mut self) {
        self.expanded.clear();
        self.cursor = 0;
        self.assets.clear();
        self.asset_cursor = 0;
        self.assets_folder = None;
        self.assets_loading = false;
        self.asset_h_scroll = 0;
        self.sort_column = SortColumn::default();
        self.sort_desc = false;
        self.search_input = false;
        self.search_text.clear();
        self.search_results = false;
        self.search_query.clear();
        self.search_rows.clear();
        self.search_truncated = false;
        self.search_cursor = 0;
        self.search_h_scroll = 0;
        self.search_loading = false;
        self.search_geometric = false;
        self.search_sort = None;
        self.search_sort_desc = false;
        self.geo_input = false;
        self.threshold_text.clear();
        self.geo_reference = None;
        self.detail = None;
        self.help_open = false;
        self.file_picker = None;
        self.last_download = None;
        self.last_upload = None;
    }

    /// Order `assets` by the current sort column. Ties fall back to the name so
    /// the order stays stable and readable whatever the column. `None` values
    /// (an asset with no timestamp, say) sort before any value in ascending
    /// order.
    fn sort_assets(&mut self) {
        let column = self.sort_column;
        let desc = self.sort_desc;
        self.assets.sort_by(|a, b| {
            let primary = match column {
                SortColumn::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortColumn::Assembly => a.is_assembly.cmp(&b.is_assembly),
                SortColumn::Type => a.extension.cmp(&b.extension),
                SortColumn::Status => a.status.to_lowercase().cmp(&b.status.to_lowercase()),
                SortColumn::Created => a.created_at.cmp(&b.created_at),
                SortColumn::Updated => a.updated_at.cmp(&b.updated_at),
                SortColumn::Uuid => a.uuid.cmp(&b.uuid),
                // The folder grid's cycle never selects these: they are the
                // search grid's columns.
                SortColumn::Path | SortColumn::Similarity => Ordering::Equal,
            };
            let tiebreak = a.name.to_lowercase().cmp(&b.name.to_lowercase());
            let order = primary.then(tiebreak);
            if desc { order.reverse() } else { order }
        });
    }

    /// Sort the search results by the window's active sort column. With no
    /// column active (`None`) the results stay in the API's own order —
    /// relevance for a text search, similarity for a geometric one — which is
    /// what the window shows until `s` sorts it.
    fn sort_search_rows(&mut self) {
        let Some(column) = self.search_sort else {
            return;
        };
        let desc = self.search_sort_desc;
        self.search_rows.sort_by(|a, b| {
            let primary = match column {
                SortColumn::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortColumn::Path => a.path.to_lowercase().cmp(&b.path.to_lowercase()),
                SortColumn::Assembly => a.is_assembly.cmp(&b.is_assembly),
                SortColumn::Type => a.extension.cmp(&b.extension),
                SortColumn::Status => a.status.to_lowercase().cmp(&b.status.to_lowercase()),
                SortColumn::Created => a.created_at.cmp(&b.created_at),
                SortColumn::Updated => a.updated_at.cmp(&b.updated_at),
                SortColumn::Uuid => a.uuid.cmp(&b.uuid),
                // A text match carries no similarity; in the geometric window
                // every match has one, so the comparison never meets a `None`.
                SortColumn::Similarity => a
                    .similarity
                    .partial_cmp(&b.similarity)
                    .unwrap_or(Ordering::Equal),
            };
            let tiebreak = a.name.to_lowercase().cmp(&b.name.to_lowercase());
            let order = primary.then(tiebreak);
            if desc { order.reverse() } else { order }
        });
    }

    /// Fold a mouse event into state. A click focuses the pane it lands in and
    /// moves that pane's cursor to the row clicked; a click on a folder
    /// also shows its assets, and one on its `[+]`/`[-]` marker expands it (and
    /// shows its assets) or collapses it; the wheel scrolls the pane
    /// under the pointer (or the focused pane when the pointer is over chrome);
    /// a horizontal swipe scrolls the asset grid. Geometry and the lists' scroll
    /// offsets come from [`crate::ui`], so a click lands on the row actually
    /// under the pointer — including when that pane is scrolled.
    pub fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        area: Rect,
        ui: &UiState,
        cmd_tx: &UnboundedSender<ApiCommand>,
    ) {
        // The sign-in modal, the pickers, the error overlay, the help pane, the
        // details popup, the threshold box and the search windows are modal:
        // the mouse is ignored while any of them is open.
        if self.sign_in_open()
            || self.picker_open
            || self.theme_picker_open
            || self.file_picker_open()
            || self.error_overlay
            || self.help_open
            || self.detail.is_some()
            || self.geo_input
            || self.search_input
            || self.search_results
        {
            return;
        }
        let (tree_area, assets_area) = pane_areas(area, self.tree_percent);
        let position = Position {
            x: mouse.column,
            y: mouse.row,
        };
        let over_tree = tree_area.contains(position);
        let over_assets = assets_area.contains(position);

        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if over_tree {
                    self.focus = Focus::Tree;
                    if let Some(index) = tree_row_at(tree_area, mouse.row, ui.tree_list.offset()) {
                        self.cursor = index.min(self.rows.len().saturating_sub(1));
                        // Below the last row there is no folder to act on, even
                        // though the cursor clamps to that row. The root has no
                        // UUID and cannot collapse, so its marker is just part
                        // of the row.
                        if let Some(row) = self.rows.get(index) {
                            let on_marker =
                                row.uuid.is_some() && on_tree_marker(tree_area, mouse.column, row);
                            if on_marker && row.expanded {
                                self.collapse_folder();
                            } else {
                                if on_marker {
                                    self.expand_folder();
                                }
                                self.show_folder_assets(cmd_tx);
                            }
                        }
                    }
                } else if over_assets {
                    self.focus = Focus::Assets;
                    if let Some(index) =
                        asset_row_at(assets_area, mouse.row, ui.asset_table.offset())
                    {
                        self.asset_cursor = index.min(self.assets.len().saturating_sub(1));
                    }
                }
            }
            MouseEventKind::ScrollUp => {
                self.wheel_scroll(-(WHEEL_STEP as i64), over_tree, over_assets)
            }
            MouseEventKind::ScrollDown => {
                self.wheel_scroll(WHEEL_STEP as i64, over_tree, over_assets)
            }
            MouseEventKind::ScrollLeft if over_assets => {
                self.scroll_assets_h(-i32::from(H_SCROLL_STEP))
            }
            MouseEventKind::ScrollRight if over_assets => {
                self.scroll_assets_h(i32::from(H_SCROLL_STEP))
            }
            _ => {}
        }
    }

    /// Move the cursor of the pane under the pointer (or the focused pane when
    /// the pointer is over chrome) by `delta` rows, clamped to the list.
    fn wheel_scroll(&mut self, delta: i64, over_tree: bool, over_assets: bool) {
        let target = if over_tree {
            Focus::Tree
        } else if over_assets {
            Focus::Assets
        } else {
            self.focus
        };
        let (cursor, len) = match target {
            Focus::Tree => (&mut self.cursor, self.rows.len()),
            Focus::Assets => (&mut self.asset_cursor, self.assets.len()),
        };
        *cursor = ((*cursor as i64 + delta).clamp(0, len.saturating_sub(1) as i64)) as usize;
    }

    /// Rebuild the flattened, visible tree rows from the hierarchy and the
    /// expanded set.
    fn rebuild_rows(&mut self) {
        let Some(hierarchy) = self.hierarchy.clone() else {
            self.rows.clear();
            return;
        };

        let mut rows = vec![TreeRow {
            depth: 0,
            uuid: None,
            name: "/".to_string(),
            has_children: !hierarchy.root_uuids.is_empty(),
            expanded: true,
            is_last: true,
            guides: Vec::new(),
        }];

        let roots = sort_uuids_by_name(&hierarchy.root_uuids, &hierarchy);
        for (index, root_uuid) in roots.iter().enumerate() {
            push_folder(
                &mut rows,
                &hierarchy,
                &self.expanded,
                *root_uuid,
                1,
                index + 1 == roots.len(),
                &[],
            );
        }

        self.rows = rows;
        self.clamp_cursor();
    }
}

/// Return `uuids` sorted by folder name (case-sensitive), so the tree reads
/// alphabetically regardless of the order the hierarchy stores them in.
fn sort_uuids_by_name(uuids: &[Uuid], hierarchy: &FolderHierarchy) -> Vec<Uuid> {
    let mut sorted = uuids.to_vec();
    sorted.sort_by(|a, b| {
        let name_of = |id: &Uuid| {
            hierarchy
                .nodes
                .get(id)
                .map(|n| n.name().to_string())
                .unwrap_or_default()
        };
        name_of(a).cmp(&name_of(b))
    });
    sorted
}

/// Append a folder (and, when expanded, its subfolders) to `rows`. Subfolders are
/// sorted by name so the tree reads alphabetically. `is_last` marks the final
/// sibling (it gets the `└─` connector); `guides` records, per ancestor level,
/// whether that ancestor still has later siblings, so children know whether to
/// keep drawing its `│` guide.
fn push_folder(
    rows: &mut Vec<TreeRow>,
    hierarchy: &FolderHierarchy,
    expanded: &HashSet<Uuid>,
    uuid: Uuid,
    depth: usize,
    is_last: bool,
    guides: &[bool],
) {
    let Some(node) = hierarchy.nodes.get(&uuid) else {
        return;
    };
    let has_children = !node.children.is_empty();
    let is_expanded = expanded.contains(&uuid);

    rows.push(TreeRow {
        depth,
        uuid: Some(uuid),
        name: node.name().to_string(),
        has_children,
        expanded: is_expanded,
        is_last,
        guides: guides.to_vec(),
    });

    if is_expanded {
        let children = sort_uuids_by_name(&node.children, hierarchy);
        // This folder's children sit one level deeper; they keep this folder's
        // guide line only while it is not the last sibling.
        let mut child_guides = guides.to_vec();
        child_guides.push(!is_last);
        for (index, child) in children.iter().enumerate() {
            push_folder(
                rows,
                hierarchy,
                expanded,
                *child,
                depth + 1,
                index + 1 == children.len(),
                &child_guides,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use tokio::sync::mpsc;

    use pcli2::folder_hierarchy::FolderNode;
    use pcli2::model::FolderResponse;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn folder(name: &str, uuid: Uuid, parent: Option<Uuid>) -> FolderResponse {
        let mut folder = FolderResponse::new(name);
        folder.uuid = uuid;
        folder.parent_folder_uuid = parent;
        folder
    }

    /// A small hierarchy with deliberately unsorted roots:
    ///
    /// ```text
    /// /
    /// ├── zeta   (child: inner)
    /// ├── alpha  (leaf)
    /// └── mid    (child: sub)
    /// ```
    ///
    /// Returns the hierarchy plus a name -> uuid map for the tests to reference.
    fn build_fixture() -> (FolderHierarchy, HashMap<String, Uuid>) {
        let (zeta, inner) = (Uuid::new_v4(), Uuid::new_v4());
        let (alpha, mid, sub) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());

        let mut nodes = HashMap::new();
        nodes.insert(
            alpha,
            FolderNode {
                folder: folder("alpha", alpha, None),
                children: vec![],
            },
        );
        nodes.insert(
            inner,
            FolderNode {
                folder: folder("inner", inner, Some(zeta)),
                children: vec![],
            },
        );
        nodes.insert(
            zeta,
            FolderNode {
                folder: folder("zeta", zeta, None),
                children: vec![inner],
            },
        );
        nodes.insert(
            sub,
            FolderNode {
                folder: folder("sub", sub, Some(mid)),
                children: vec![],
            },
        );
        nodes.insert(
            mid,
            FolderNode {
                folder: folder("mid", mid, None),
                children: vec![sub],
            },
        );

        let hierarchy = FolderHierarchy {
            nodes,
            root_uuids: vec![zeta, alpha, mid], // unsorted on purpose
        };

        let uuids = HashMap::from([
            ("alpha".to_string(), alpha),
            ("mid".to_string(), mid),
            ("zeta".to_string(), zeta),
            ("inner".to_string(), inner),
            ("sub".to_string(), sub),
        ]);

        (hierarchy, uuids)
    }

    fn loaded_app() -> App {
        let (hierarchy, _) = build_fixture();
        let mut app = App::new();
        app.handle_msg(UiMsg::TreeLoaded { hierarchy });
        app
    }

    fn row_names(app: &App) -> Vec<String> {
        app.rows().iter().map(|r| r.name.clone()).collect()
    }

    /// An asset row for the sorting tests. Only the fields that matter to the
    /// column under test are filled in; the rest are neutral.
    fn asset(name: &str) -> AssetRow {
        AssetRow {
            name: name.to_string(),
            uuid: String::new(),
            is_assembly: false,
            extension: None,
            status: "finished".to_string(),
            created_at: None,
            updated_at: None,
        }
    }

    /// A search row for the search tests.
    fn search_row(name: &str) -> SearchRow {
        SearchRow {
            name: name.to_string(),
            uuid: "00000000-0000-0000-0000-000000000001".to_string(),
            path: format!("/fixtures/{name}.glb"),
            is_assembly: false,
            extension: Some("glb".into()),
            status: "finished".to_string(),
            created_at: Some("2026-01-01T00:00:00Z".to_string()),
            updated_at: None,
            // A text match carries no similarity.
            similarity: None,
        }
    }

    /// A mouse event at `(column, row)`.
    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn sort_cycle_and_reverse() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        // Sorting is an asset-pane action; switch focus there first.
        app.focus = Focus::Assets;
        app.assets = vec![asset("b"), asset("a")];

        assert_eq!(app.sort_column(), SortColumn::Name);
        app.handle_key(key(KeyCode::Char('s')), &tx);
        assert_eq!(app.sort_column(), SortColumn::Assembly);
        app.handle_key(key(KeyCode::Char('s')), &tx);
        assert_eq!(app.sort_column(), SortColumn::Type);
        app.handle_key(key(KeyCode::Char('s')), &tx);
        assert_eq!(app.sort_column(), SortColumn::Status);
        // Wraps around after Uuid.
        app.sort_column = SortColumn::Uuid;
        app.handle_key(key(KeyCode::Char('s')), &tx);
        assert_eq!(app.sort_column(), SortColumn::Name);

        // S flips the direction without changing the column.
        let column = app.sort_column();
        app.handle_key(key(KeyCode::Char('S')), &tx);
        assert!(app.sort_desc());
        assert_eq!(app.sort_column(), column);
        app.handle_key(key(KeyCode::Char('S')), &tx);
        assert!(!app.sort_desc());
    }

    #[test]
    fn sort_orders_by_the_chosen_column() {
        let mut app = loaded_app();
        // Deliberately unsorted: name, extension and created date disagree.
        let mut rows = vec![asset("charlie"), asset("alpha"), asset("bravo")];
        rows[0].extension = Some("stl".into());
        rows[0].created_at = Some("2026-01-03T00:00:00Z".into());
        rows[1].extension = Some("glb".into());
        rows[1].created_at = Some("2026-01-01T00:00:00Z".into());
        rows[2].extension = Some("par".into());
        rows[2].created_at = Some("2026-01-02T00:00:00Z".into());
        app.assets = rows;

        // Default: by name (alpha, bravo, charlie).
        app.sort_assets();
        let names: Vec<&str> = app.assets().iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["alpha", "bravo", "charlie"]);

        // Same column, reversed: charlie first.
        app.sort_desc = true;
        app.sort_assets();
        assert_eq!(app.assets()[0].name, "charlie");

        // By extension ascending: glb, par, stl.
        app.sort_column = SortColumn::Type;
        app.sort_desc = false;
        app.sort_assets();
        let exts: Vec<&str> = app
            .assets()
            .iter()
            .filter_map(|r| r.extension.as_deref())
            .collect();
        assert_eq!(exts, ["glb", "par", "stl"]);

        // By created ascending: the 01-01 asset first.
        app.sort_column = SortColumn::Created;
        app.sort_assets();
        assert_eq!(app.assets()[0].name, "alpha");
    }

    #[test]
    fn sort_orders_by_assembly_and_uuid() {
        let mut app = loaded_app();
        let mut rows = vec![asset("b"), asset("a"), asset("c")];
        rows[0].is_assembly = true;
        rows[0].uuid = "00000000-0000-0000-0000-000000000003".into();
        rows[1].uuid = "00000000-0000-0000-0000-000000000001".into();
        rows[2].uuid = "00000000-0000-0000-0000-000000000002".into();
        app.assets = rows;

        // By assembly ascending: the non-assembly rows (false) sort before the
        // assembly (true); the two false rows tie-break on name (a before c).
        app.sort_column = SortColumn::Assembly;
        app.sort_desc = false;
        app.sort_assets();
        assert!(!app.assets()[0].is_assembly);
        assert!(!app.assets()[1].is_assembly);
        assert!(app.assets()[2].is_assembly);

        // By uuid ascending: the …0001 uuid sorts first.
        app.sort_column = SortColumn::Uuid;
        app.sort_desc = false;
        app.sort_assets();
        assert_eq!(app.assets()[0].uuid, "00000000-0000-0000-0000-000000000001");
    }

    #[test]
    fn file_extension_is_the_part_after_the_last_dot() {
        assert_eq!(file_extension("rivet_medium.glb").as_deref(), Some("glb"));
        assert_eq!(file_extension("archive.tar.gz").as_deref(), Some("gz"));
        assert_eq!(file_extension("no_extension"), None);
        assert_eq!(file_extension("trailing."), None);
    }

    #[test]
    fn spinner_tracks_the_request_in_flight() {
        // A fresh app is connecting: the spinner runs from the first frame.
        let mut app = App::new();
        assert!(app.request_in_flight());
        assert_eq!(app.request_label(), "Connecting");

        // The first tree arrival clears it.
        let (hierarchy, _) = build_fixture();
        app.handle_msg(UiMsg::TreeLoaded { hierarchy });
        assert!(!app.request_in_flight());

        // `r` sends a refresh: the spinner runs again, with its own label.
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('r')), &tx);
        assert!(app.request_in_flight());
        assert_eq!(app.request_label(), "Refreshing tree");

        // Ticking advances the animation frame (the header spinner reads it).
        let frame = app.spinner_frame();
        app.tick_spinner();
        assert_eq!(app.spinner_frame(), frame.wrapping_add(1));

        // The refreshed tree clears it again.
        let (hierarchy, _) = build_fixture();
        app.handle_msg(UiMsg::TreeLoaded { hierarchy });
        assert!(!app.request_in_flight());
    }

    #[test]
    fn tree_roots_are_sorted_by_name() {
        let app = loaded_app();
        let names = row_names(&app);
        // Row 0 is the synthetic root; the rest are the top-level folders, sorted.
        assert_eq!(names[0], "/");
        assert_eq!(&names[1..], &["alpha", "mid", "zeta"]);
    }

    #[test]
    fn open_expands_and_collapse_hides_children() {
        let (hierarchy, uuids) = build_fixture();
        let mut app = App::new();
        app.handle_msg(UiMsg::TreeLoaded { hierarchy });
        let (tx, mut rx) = mpsc::unbounded_channel();

        // Sorted roots are alpha, mid, zeta at rows 1..3; move to zeta (row 3).
        for _ in 0..3 {
            app.handle_key(key(KeyCode::Char('j')), &tx);
        }
        assert_eq!(app.rows()[app.cursor()].name, "zeta");

        // Open it: expand (child appears) and request its assets.
        app.handle_key(key(KeyCode::Char('l')), &tx);
        assert!(row_names(&app).contains(&"inner".to_string()));
        match rx.try_recv() {
            Ok(ApiCommand::ListAssets(uuid)) => {
                assert_eq!(uuid, Some(uuids["zeta"]))
            }
            other => panic!("expected ListAssets(zeta), got {other:?}"),
        }

        // Collapse it: the child disappears again.
        app.handle_key(key(KeyCode::Char('h')), &tx);
        assert!(!row_names(&app).contains(&"inner".to_string()));
    }

    #[test]
    fn cursor_clamps_at_both_ends() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();

        // Up from the top stays at 0.
        app.handle_key(key(KeyCode::Char('k')), &tx);
        assert_eq!(app.cursor(), 0);

        // Down past the end clamps to the last row.
        for _ in 0..10 {
            app.handle_key(key(KeyCode::Char('j')), &tx);
        }
        assert_eq!(app.cursor(), app.rows().len() - 1);
    }

    #[test]
    fn tab_switches_focus() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();

        assert_eq!(app.focus(), Focus::Tree);
        app.handle_key(key(KeyCode::Tab), &tx);
        assert_eq!(app.focus(), Focus::Assets);
        app.handle_key(key(KeyCode::Tab), &tx);
        assert_eq!(app.focus(), Focus::Tree);
    }

    #[test]
    fn backtab_switches_panes_in_reverse() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();

        // With two panes, Shift+Tab is the same toggle as Tab.
        assert_eq!(app.focus(), Focus::Tree);
        app.handle_key(key(KeyCode::BackTab), &tx);
        assert_eq!(app.focus(), Focus::Assets);
        app.handle_key(key(KeyCode::BackTab), &tx);
        assert_eq!(app.focus(), Focus::Tree);
    }

    #[test]
    fn arrows_scroll_the_asset_grid() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;

        app.handle_key(key(KeyCode::Right), &tx);
        assert_eq!(app.asset_h_scroll(), H_SCROLL_STEP);
        app.handle_key(key(KeyCode::Right), &tx);
        assert_eq!(app.asset_h_scroll(), 2 * H_SCROLL_STEP);

        // Left scrolls back, and never goes below zero.
        for _ in 0..10 {
            app.handle_key(key(KeyCode::Left), &tx);
        }
        assert_eq!(app.asset_h_scroll(), 0);
    }

    #[test]
    fn mouse_click_focuses_the_pane_and_selects_a_row() {
        let mut app = loaded_app();
        let area = Rect::new(0, 0, 120, 40);
        let (tree_area, assets_area) = pane_areas(area, app.tree_percent());
        let ui = UiState::default();
        let (tx, _rx) = mpsc::unbounded_channel();

        // The tree list body starts one row below the top border; the third
        // body row is index 2.
        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 10, tree_area.y + 3),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.focus(), Focus::Tree);
        assert_eq!(app.cursor(), 2);
        app.assets = vec![asset("a"), asset("b"), asset("c")];

        // The asset table's first body row is two rows below the top border
        // (border, then header), so this click picks the second asset.
        app.handle_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                60,
                assets_area.y + 3,
            ),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.focus(), Focus::Assets);
        assert_eq!(app.asset_cursor(), 1);
    }

    #[test]
    fn the_bracket_keys_move_the_divider_and_stop_at_the_bounds() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();

        // The divider starts at the default split.
        assert_eq!(app.tree_percent(), DEFAULT_TREE_PERCENT);

        // `[` shrinks the tree, `]` grows it, one step at a time.
        app.handle_key(key(KeyCode::Char('[')), &tx);
        assert_eq!(app.tree_percent(), DEFAULT_TREE_PERCENT - TREE_RESIZE_STEP);
        app.handle_key(key(KeyCode::Char(']')), &tx);
        app.handle_key(key(KeyCode::Char(']')), &tx);
        assert_eq!(app.tree_percent(), DEFAULT_TREE_PERCENT + TREE_RESIZE_STEP);

        // Neither pane is ever squeezed out: the bounds hold no matter how
        // many presses come in.
        for _ in 0..50 {
            app.handle_key(key(KeyCode::Char('[')), &tx);
        }
        assert_eq!(app.tree_percent(), MIN_TREE_PERCENT);
        for _ in 0..50 {
            app.handle_key(key(KeyCode::Char(']')), &tx);
        }
        assert_eq!(app.tree_percent(), MAX_TREE_PERCENT);
    }

    #[test]
    fn the_divider_moves_where_the_clicks_land() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        let area = Rect::new(0, 0, 120, 40);
        let ui = UiState::default();
        app.assets = vec![asset("a"), asset("b")];

        // Shrink the tree to its bound, so a click just right of the tree's
        // edge lands in the asset pane rather than the tree's.
        for _ in 0..50 {
            app.handle_key(key(KeyCode::Char('[')), &tx);
        }
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        let click_x = tree_area.x + tree_area.width + 1;
        app.handle_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                click_x,
                tree_area.y + 2,
            ),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.focus(), Focus::Assets);

        // Grow it back to the bound: the same column is now tree territory.
        for _ in 0..50 {
            app.handle_key(key(KeyCode::Char(']')), &tx);
        }
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        app.focus = Focus::Assets; // reset, so the click must move the focus
        app.handle_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                click_x,
                tree_area.y + 2,
            ),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.focus(), Focus::Tree);
    }

    #[test]
    fn mouse_click_on_a_scrolled_list_selects_the_visible_row() {
        let mut app = loaded_app();
        let area = Rect::new(0, 0, 120, 40);
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        // The list is scrolled so the first visible row is index 2 (as if the
        // user had wheeled down). A click on the first visible screen row must
        // select index 2, not index 0.
        let mut ui = UiState::default();
        let (tx, _rx) = mpsc::unbounded_channel();
        *ui.tree_list.offset_mut() = 2;

        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 10, tree_area.y + 1),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.cursor(), 2);
    }

    /// The column of a tree row's `[+]`/`[-]` marker: past the pane's border and
    /// three columns of guides/connector per level.
    fn marker_x(pane: Rect, depth: u16) -> u16 {
        pane.x + 1 + 3 * depth
    }

    #[test]
    fn clicking_a_folder_marker_expands_and_collapses_it() {
        let (hierarchy, uuids) = build_fixture();
        let mut app = App::new();
        app.handle_msg(UiMsg::TreeLoaded { hierarchy });
        let (tx, mut rx) = mpsc::unbounded_channel();
        let area = Rect::new(0, 0, 120, 40);
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        let ui = UiState::default();
        app.focus = Focus::Assets;

        // Rows are /, alpha, mid, zeta: `mid` is index 2, one level deep.
        let click = mouse(
            MouseEventKind::Down(MouseButton::Left),
            marker_x(tree_area, 1),
            tree_area.y + 3,
        );
        app.handle_mouse(click, area, &ui, &tx);
        assert_eq!(app.focus(), Focus::Tree);
        assert_eq!(app.cursor(), 2);
        assert_eq!(row_names(&app), ["/", "alpha", "mid", "sub", "zeta"]);
        // Expanding is what `l` does, so the folder's assets are requested.
        match rx.try_recv() {
            Ok(ApiCommand::ListAssets(uuid)) => assert_eq!(uuid, Some(uuids["mid"])),
            other => panic!("expected ListAssets(mid), got {other:?}"),
        }

        // The same click collapses it again, without another request.
        app.handle_mouse(click, area, &ui, &tx);
        assert_eq!(row_names(&app), ["/", "alpha", "mid", "zeta"]);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn clicking_a_folder_shows_its_assets_without_expanding_it() {
        let (hierarchy, uuids) = build_fixture();
        let mut app = App::new();
        app.handle_msg(UiMsg::TreeLoaded { hierarchy });
        let (tx, mut rx) = mpsc::unbounded_channel();
        let area = Rect::new(0, 0, 120, 40);
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        let ui = UiState::default();
        let marker = marker_x(tree_area, 1);
        let mut click = |app: &mut App, column: u16, body_row: u16| {
            let event = mouse(
                MouseEventKind::Down(MouseButton::Left),
                column,
                tree_area.y + 1 + body_row,
            );
            app.handle_mouse(event, area, &ui, &tx);
            // Nothing here expands or collapses a folder.
            assert_eq!(row_names(app), ["/", "alpha", "mid", "zeta"]);
            match rx.try_recv() {
                Ok(ApiCommand::ListAssets(folder)) => Some(folder),
                Ok(other) => panic!("expected ListAssets, got {other:?}"),
                Err(_) => None,
            }
        };

        // zeta's name, the connector before mid's marker, where the leaf
        // `alpha` would have a marker, and the root's marker.
        assert_eq!(click(&mut app, marker + 4, 3), Some(Some(uuids["zeta"])));
        assert_eq!(click(&mut app, marker - 1, 2), Some(Some(uuids["mid"])));
        assert_eq!(click(&mut app, marker, 1), Some(Some(uuids["alpha"])));
        assert_eq!(
            click(&mut app, marker_x(tree_area, 0), 0),
            Some(None),
            "the root lists the tenant's own assets"
        );
        assert_eq!(app.focus(), Focus::Tree);

        // A result for a folder clicked earlier is not shown for this one.
        app.handle_msg(UiMsg::AssetsLoaded {
            folder: Some(uuids["zeta"]),
            rows: vec![asset("stale")],
        });
        assert!(app.assets().is_empty());
        app.handle_msg(UiMsg::AssetsLoaded {
            folder: None,
            rows: vec![asset("fresh")],
        });
        assert_eq!(app.assets().len(), 1);

        // Clicking the folder already shown keeps the grid as it is, and so
        // does the blank space below the last row.
        assert_eq!(click(&mut app, marker, 0), None);
        assert_eq!(click(&mut app, marker, 10), None);
        assert_eq!(app.cursor(), 3);
        assert_eq!(app.assets().len(), 1);
    }

    #[test]
    fn a_marker_click_on_a_scrolled_tree_toggles_the_visible_row() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        let area = Rect::new(0, 0, 120, 40);
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        // The first visible row is index 2 (`mid`), so the second is `zeta`.
        let mut ui = UiState::default();
        *ui.tree_list.offset_mut() = 2;

        app.handle_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                marker_x(tree_area, 1),
                tree_area.y + 2,
            ),
            area,
            &ui,
            &tx,
        );
        assert_eq!(row_names(&app), ["/", "alpha", "mid", "zeta", "inner"]);
    }

    #[test]
    fn a_marker_click_is_ignored_behind_a_picker() {
        let mut app = loaded_app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let area = Rect::new(0, 0, 120, 40);
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        let ui = UiState::default();
        app.theme_picker_open = true;

        app.handle_mouse(
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                marker_x(tree_area, 1),
                tree_area.y + 4,
            ),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.cursor(), 0);
        assert_eq!(app.rows().len(), 4);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn mouse_wheel_scrolls_the_pane_under_the_pointer() {
        let mut app = loaded_app();
        let area = Rect::new(0, 0, 120, 40);
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        let ui = UiState::default();
        let (tx, _rx) = mpsc::unbounded_channel();

        // Rows are /, alpha, mid, zeta (4 rows): one notch down, then up.
        app.handle_mouse(
            mouse(MouseEventKind::ScrollDown, 5, tree_area.y + 2),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.cursor(), WHEEL_STEP);
        app.handle_mouse(
            mouse(MouseEventKind::ScrollUp, 5, tree_area.y + 2),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.cursor(), 0);
    }

    #[test]
    fn open_root_requests_root_assets() {
        let mut app = loaded_app();
        let (tx, mut rx) = mpsc::unbounded_channel();

        // The cursor starts on the synthetic root; open it. (crossterm parses a
        // real Enter keypress as KeyCode::Enter, never Char('\r').)
        app.handle_key(key(KeyCode::Enter), &tx);
        match rx.try_recv() {
            Ok(ApiCommand::ListAssets(uuid)) => assert_eq!(uuid, None),
            other => panic!("expected ListAssets(None), got {other:?}"),
        }
        assert_eq!(app.active_folder_path(), "/");
    }

    #[test]
    fn connector_metadata_marks_last_siblings_and_guides() {
        let (hierarchy, _) = build_fixture();
        let mut app = App::new();
        app.handle_msg(UiMsg::TreeLoaded { hierarchy });
        let (tx, _rx) = mpsc::unbounded_channel();

        // Expand zeta (the last root) so its child `inner` becomes visible.
        for _ in 0..3 {
            app.handle_key(key(KeyCode::Char('j')), &tx);
        }
        app.handle_key(key(KeyCode::Char('l')), &tx);

        let row = |name: &str| app.rows().iter().find(|r| r.name == name).unwrap();
        // Roots are alpha, mid, zeta: zeta is last, so it gets the └─ connector
        // and no ancestor guides; alpha and mid are ├─.
        assert!(row("zeta").is_last);
        assert!(row("zeta").guides.is_empty());
        assert!(!row("alpha").is_last);
        assert!(!row("mid").is_last);
        // `inner` is zeta's only (hence last) child. zeta is itself the last
        // root, so inner's guide line is blank, not a continuing │.
        assert!(row("inner").is_last);
        assert_eq!(row("inner").guides, vec![false]);
    }

    #[test]
    fn breadcrumb_segments_follow_the_cursor() {
        let (hierarchy, _) = build_fixture();
        let mut app = App::new();
        app.handle_msg(UiMsg::TreeLoaded { hierarchy });

        // The synthetic root has no segments of its own.
        assert!(app.breadcrumb_segments().is_empty());

        let (tx, _rx) = mpsc::unbounded_channel();
        // Move onto zeta, then expand and step into its child `inner`.
        for _ in 0..3 {
            app.handle_key(key(KeyCode::Char('j')), &tx);
        }
        assert_eq!(app.breadcrumb_segments(), vec!["zeta".to_string()]);
        app.handle_key(key(KeyCode::Char('l')), &tx);
        app.handle_key(key(KeyCode::Char('j')), &tx);
        assert_eq!(
            app.breadcrumb_segments(),
            vec!["zeta".to_string(), "inner".to_string()]
        );
    }

    #[test]
    fn page_keys_jump_by_the_page_size() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.set_page_size(2);

        // Rows are /, alpha, mid, zeta (4 rows).
        app.handle_key(key(KeyCode::PageDown), &tx);
        assert_eq!(app.cursor(), 2);
        app.handle_key(key(KeyCode::PageDown), &tx);
        assert_eq!(app.cursor(), 3, "clamps at the last row");
        app.handle_key(key(KeyCode::PageUp), &tx);
        assert_eq!(app.cursor(), 1);
    }

    #[test]
    fn active_folder_uuid_tracks_the_opened_folder() {
        let (hierarchy, uuids) = build_fixture();
        let mut app = App::new();
        app.handle_msg(UiMsg::TreeLoaded { hierarchy });
        let (tx, _rx) = mpsc::unbounded_channel();

        assert_eq!(app.active_folder_uuid(), None);
        // Opening the synthetic root selects the tenant root, which has no UUID.
        app.handle_key(key(KeyCode::Enter), &tx);
        assert_eq!(app.active_folder_uuid(), None);
        // Opening zeta makes it the active folder.
        for _ in 0..3 {
            app.handle_key(key(KeyCode::Char('j')), &tx);
        }
        app.handle_key(key(KeyCode::Char('l')), &tx);
        assert_eq!(app.active_folder_uuid(), Some(uuids["zeta"]));
    }

    #[test]
    fn error_overlay_opens_by_takes_the_keys() {
        let mut app = loaded_app();
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::ListingAssets,
            message: "connection reset by peer (os error 54)".to_string(),
        });

        // The overlay opens by itself and the failure is kept whole.
        assert!(app.error_overlay_open());
        let error = app.error().expect("an error is kept");
        assert_eq!(error.operation, ErrorOperation::ListingAssets);
        assert_eq!(error.message, "connection reset by peer (os error 54)");
        // The failed request is no longer in flight.
        assert!(!app.request_in_flight());

        // The overlay is modal: navigation keys are ignored.
        let (tx, _rx) = mpsc::unbounded_channel();
        let cursor = app.cursor();
        app.handle_key(key(KeyCode::Char('j')), &tx);
        assert_eq!(app.cursor(), cursor);
        app.handle_key(key(KeyCode::Tab), &tx);
        assert_eq!(app.focus(), Focus::Tree);
    }

    #[test]
    fn esc_dismisses_and_e_reopens() {
        let mut app = loaded_app();
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::RefreshingTree,
            message: "Could not refresh the folder tree: down".to_string(),
        });
        let (tx, _rx) = mpsc::unbounded_channel();

        // Esc dismisses the overlay; the chip stays (the error is kept).
        app.handle_key(key(KeyCode::Esc), &tx);
        assert!(!app.error_overlay_open());
        assert!(app.error().is_some());

        // `e` reopens the overlay.
        app.handle_key(key(KeyCode::Char('e')), &tx);
        assert!(app.error_overlay_open());
    }

    #[test]
    fn retry_resends_the_failed_request() {
        // A failed listing retries with a listing of the folder that is open.
        let (hierarchy, uuids) = build_fixture();
        let mut app = App::new();
        app.handle_msg(UiMsg::TreeLoaded { hierarchy });
        let (tx, mut rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('j')), &tx); // alpha
        app.handle_key(key(KeyCode::Char('l')), &tx); // open it
        rx.try_recv().ok(); // discard the ListAssets the open sent
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::ListingAssets,
            message: "Could not list assets: down".to_string(),
        });
        app.handle_key(key(KeyCode::Char('r')), &tx);
        match rx.try_recv() {
            Ok(ApiCommand::ListAssets(folder)) => {
                assert_eq!(folder, Some(uuids["alpha"]))
            }
            other => panic!("expected ListAssets(alpha), got {other:?}"),
        }
        // The retry closes the overlay and runs the spinner.
        assert!(!app.error_overlay_open());
        assert!(app.request_in_flight());

        // A tree failure retries with a refresh.
        let mut app = loaded_app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::RefreshingTree,
            message: "Could not refresh the folder tree: down".to_string(),
        });
        app.handle_key(key(KeyCode::Char('r')), &tx);
        match rx.try_recv() {
            Ok(ApiCommand::RefreshTree) => {}
            other => panic!("expected RefreshTree, got {other:?}"),
        }

        // A startup failure also retries with a refresh; the worker re-runs
        // the whole startup sequence in that state.
        let mut app = App::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::Connecting,
            message: "Could not connect to Physna: down".to_string(),
        });
        app.handle_key(key(KeyCode::Char('r')), &tx);
        match rx.try_recv() {
            Ok(ApiCommand::RefreshTree) => {}
            other => panic!("expected RefreshTree, got {other:?}"),
        }
    }

    #[test]
    fn success_clears_the_matching_error() {
        // A tree that arrives clears a tree/startup failure...
        let mut app = loaded_app();
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::RefreshingTree,
            message: "down".to_string(),
        });
        let (hierarchy, _) = build_fixture();
        app.handle_msg(UiMsg::TreeLoaded { hierarchy });
        assert!(app.error().is_none());
        assert!(!app.error_overlay_open());

        // ...but not an asset-listing failure (unrelated operation).
        let mut app = loaded_app();
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::ListingAssets,
            message: "down".to_string(),
        });
        let (hierarchy, _) = build_fixture();
        app.handle_msg(UiMsg::TreeLoaded { hierarchy });
        assert!(app.assets_load_failed());

        // A listing that arrives clears the listing failure.
        let mut app = loaded_app();
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::ListingAssets,
            message: "down".to_string(),
        });
        let folder: Option<Uuid> = None; // the tenant root
        app.assets_folder = Some(folder);
        app.handle_msg(UiMsg::AssetsLoaded {
            folder,
            rows: vec![asset("a")],
        });
        assert!(app.error().is_none());
    }

    #[test]
    fn mouse_is_ignored_while_the_overlay_is_open() {
        let mut app = loaded_app();
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::ListingAssets,
            message: "down".to_string(),
        });
        let area = Rect::new(0, 0, 120, 40);
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        let ui = UiState::default();
        let (tx, _rx) = mpsc::unbounded_channel();

        // A click and a wheel both do nothing while the overlay is open.
        let cursor = app.cursor();
        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 5, tree_area.y + 2),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.cursor(), cursor);
        app.handle_mouse(
            mouse(MouseEventKind::ScrollDown, 5, tree_area.y + 2),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.cursor(), cursor);
    }

    #[test]
    fn slash_opens_the_search_input_and_enter_searches() {
        let mut app = loaded_app();
        let (tx, mut rx) = mpsc::unbounded_channel();

        // `/` opens the input box from either pane.
        app.handle_key(key(KeyCode::Char('/')), &tx);
        assert!(app.search_input_open());

        // Every printable character types; navigation keys do not leak through
        // (the box is modal over the folder view).
        for ch in "riv".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Char('j')), &tx);
        assert_eq!(app.search_text(), "rivj");
        assert_eq!(app.cursor(), 0, "the tree cursor stays put");
        app.handle_key(key(KeyCode::Backspace), &tx);
        assert_eq!(app.search_text(), "riv");

        // Enter runs the search and opens the results window.
        app.handle_key(key(KeyCode::Enter), &tx);
        assert!(!app.search_input_open());
        assert!(app.search_results_open());
        match rx.try_recv() {
            Ok(ApiCommand::Search { query }) => assert_eq!(query, "riv"),
            other => panic!("expected Search(riv), got {other:?}"),
        }

        // Esc cancels the input without searching.
        app.handle_key(key(KeyCode::Esc), &tx); // close the results window
        app.handle_key(key(KeyCode::Char('/')), &tx);
        app.handle_key(key(KeyCode::Char('x')), &tx);
        app.handle_key(key(KeyCode::Esc), &tx);
        assert!(!app.search_input_open());
        assert!(!app.search_results_open());
        assert!(rx.is_empty());
    }

    #[test]
    fn search_results_window_navigates_and_closes() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.run_search("rivet".to_string(), &tx);
        app.search_rows = vec![search_row("a"), search_row("b"), search_row("c")];
        app.search_loading = false;

        // j/k move the cursor.
        app.handle_key(key(KeyCode::Char('j')), &tx);
        assert_eq!(app.search_cursor(), 1);
        app.handle_key(key(KeyCode::Char('k')), &tx);
        assert_eq!(app.search_cursor(), 0);
        // PgDn pages (clamped at the end), g jumps back to the top.
        app.handle_key(key(KeyCode::PageDown), &tx);
        assert_eq!(app.search_cursor(), 2);
        app.handle_key(key(KeyCode::Char('g')), &tx);
        assert_eq!(app.search_cursor(), 0);
        // ←/→ scroll the grid horizontally, and never below zero.
        app.handle_key(key(KeyCode::Right), &tx);
        assert_eq!(app.search_h_scroll(), H_SCROLL_STEP);
        for _ in 0..10 {
            app.handle_key(key(KeyCode::Left), &tx);
        }
        assert_eq!(app.search_h_scroll(), 0);
        // Esc closes the window back to the folder view.
        app.handle_key(key(KeyCode::Esc), &tx);
        assert!(!app.search_results_open());
    }

    #[test]
    fn a_failed_search_opens_the_overlay_and_retries() {
        let mut app = loaded_app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        app.run_search("rivet".to_string(), &tx);
        rx.try_recv().ok(); // discard the Search the run sent

        // The failure opens the overlay on top of the results window.
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::Searching,
            message: "Could not search the tenant: down".to_string(),
        });
        assert!(app.error_overlay_open());
        assert!(app.search_results_open());
        assert!(app.search_load_failed());
        assert!(!app.search_loading());

        // `r` retries the search; the results window stays open behind.
        app.handle_key(key(KeyCode::Char('r')), &tx);
        match rx.try_recv() {
            Ok(ApiCommand::Search { query }) => assert_eq!(query, "rivet"),
            other => panic!("expected Search(rivet), got {other:?}"),
        }
        assert!(!app.error_overlay_open());
        assert!(app.search_results_open());
        assert!(app.search_loading());

        // A result for a different query is discarded; the one for the query
        // on screen lands and clears the failure.
        app.handle_msg(UiMsg::SearchResults {
            query: "other".to_string(),
            rows: vec![search_row("stale")],
            truncated: false,
        });
        assert!(app.search_rows().is_empty());
        app.handle_msg(UiMsg::SearchResults {
            query: "rivet".to_string(),
            rows: vec![search_row("hit")],
            truncated: true,
        });
        assert_eq!(app.search_rows().len(), 1);
        assert!(app.search_truncated());
        assert!(app.error().is_none());
    }

    #[test]
    fn s_sorts_the_search_results_and_cycles_the_column() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.run_search("rivet".to_string(), &tx);
        // The API's order — relevance, not alphabetical — and no sort marked.
        app.search_rows = vec![search_row("zeta"), search_row("alpha"), search_row("mid")];
        app.search_loading = false;
        assert_eq!(app.search_sort_column(), None);

        // `s` sorts by Name ascending.
        app.handle_key(key(KeyCode::Char('s')), &tx);
        assert_eq!(app.search_sort_column(), Some(SortColumn::Name));
        assert!(!app.search_sort_desc());
        let names: Vec<&str> = app.search_rows().iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["alpha", "mid", "zeta"]);

        // `s` again cycles to Path, the search grid's second column.
        app.handle_key(key(KeyCode::Char('s')), &tx);
        assert_eq!(app.search_sort_column(), Some(SortColumn::Path));

        // `S` reverses the direction: the paths (and names) flip.
        app.handle_key(key(KeyCode::Char('S')), &tx);
        assert!(app.search_sort_desc());
        let names: Vec<&str> = app.search_rows().iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["zeta", "mid", "alpha"]);
    }

    #[test]
    fn the_geometric_cycle_includes_similarity_and_the_text_cycle_does_not() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();

        // The text window has no Similarity column: from Uuid, `s` wraps to
        // Name.
        app.run_search("rivet".to_string(), &tx);
        app.search_sort = Some(SortColumn::Uuid);
        app.handle_key(key(KeyCode::Char('s')), &tx);
        assert_eq!(app.search_sort_column(), Some(SortColumn::Name));

        // The geometric window's cycle grows the Similarity column.
        app.search_sort = Some(SortColumn::Uuid);
        app.search_geometric = true;
        app.handle_key(key(KeyCode::Char('s')), &tx);
        assert_eq!(app.search_sort_column(), Some(SortColumn::Similarity));
    }

    #[test]
    fn each_run_starts_unsorted_and_reverse_starts_at_name() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.run_search("rivet".to_string(), &tx);

        // Sort, then run again: the new run starts in the API's order — the
        // sort is a view of the results on screen, not a standing preference.
        app.handle_key(key(KeyCode::Char('s')), &tx);
        assert_eq!(app.search_sort_column(), Some(SortColumn::Name));
        app.run_search("bolt".to_string(), &tx);
        assert_eq!(app.search_sort_column(), None);

        // `S` on an unsorted list starts the sort at Name, descending.
        app.handle_key(key(KeyCode::Char('S')), &tx);
        assert_eq!(app.search_sort_column(), Some(SortColumn::Name));
        assert!(app.search_sort_desc());
    }

    #[test]
    fn a_sort_pressed_while_loading_applies_when_results_arrive() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.run_search("rivet".to_string(), &tx);
        // The request is in flight; `s` marks the column before the results
        // land.
        app.handle_key(key(KeyCode::Char('s')), &tx);
        assert_eq!(app.search_sort_column(), Some(SortColumn::Name));

        // The results arrive in the API's order; the mark applies to them.
        app.handle_msg(UiMsg::SearchResults {
            query: "rivet".to_string(),
            rows: vec![search_row("zeta"), search_row("alpha")],
            truncated: false,
        });
        let names: Vec<&str> = app.search_rows().iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["alpha", "zeta"]);
    }

    #[test]
    fn mouse_is_ignored_while_a_search_window_is_open() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        let area = Rect::new(0, 0, 120, 40);
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        let ui = UiState::default();

        // The results window is modal: a click underneath does nothing.
        app.run_search("rivet".to_string(), &tx);
        let cursor = app.cursor();
        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 5, tree_area.y + 2),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.cursor(), cursor);

        // So is the input box.
        app.handle_key(key(KeyCode::Esc), &tx); // close the results window
        app.handle_key(key(KeyCode::Char('/')), &tx); // open the input box
        app.handle_mouse(
            mouse(MouseEventKind::ScrollDown, 5, tree_area.y + 2),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.cursor(), cursor);
    }

    #[test]
    fn detail_carries_every_field_the_grids_show() {
        // A folder row: every field the grid shows, and no path — the folder
        // grid never carried one.
        let row = AssetRow {
            name: "rivet.glb".to_string(),
            uuid: "0d9ff1e6-0000-0000-0000-000000000001".to_string(),
            is_assembly: true,
            extension: Some("glb".to_string()),
            status: "finished".to_string(),
            created_at: Some("2026-05-10T22:24:09.169Z".to_string()),
            updated_at: None,
        };
        let detail = AssetDetail::from(&row);
        assert_eq!(detail.name, "rivet.glb");
        assert_eq!(detail.uuid, "0d9ff1e6-0000-0000-0000-000000000001");
        assert_eq!(detail.path, None);
        assert!(detail.is_assembly);
        assert_eq!(detail.extension.as_deref(), Some("glb"));
        assert_eq!(detail.status, "finished");
        assert_eq!(
            detail.created_at.as_deref(),
            Some("2026-05-10T22:24:09.169Z")
        );
        assert_eq!(detail.updated_at, None);

        // A search row: the tenant-wide path comes along.
        let detail = AssetDetail::from(&search_row("rivet"));
        assert_eq!(detail.path.as_deref(), Some("/fixtures/rivet.glb"));
    }

    #[test]
    fn clipboard_text_is_one_field_per_line() {
        // What the popup shows and what `y` copies are the same text: the
        // fields that exist, one per line. The search row has no updated
        // timestamp, so that line is left out.
        let detail = AssetDetail::from(&search_row("rivet"));
        assert_eq!(
            detail.to_clipboard_text(),
            concat!(
                "Name: rivet\n",
                "UUID: 00000000-0000-0000-0000-000000000001\n",
                "Path: /fixtures/rivet.glb\n",
                "Assembly: no\n",
                "Type: glb\n",
                "Status: finished\n",
                "Created: 2026-01-01T00:00:00Z",
            )
        );
    }

    #[test]
    fn d_opens_the_details_popup_and_it_is_modal() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;
        app.assets = vec![asset("a"), asset("b")];
        app.asset_cursor = 1;

        // `d` opens the popup for the asset under the cursor.
        app.handle_key(key(KeyCode::Char('d')), &tx);
        let detail = app.detail().expect("the popup is open");
        assert_eq!(detail.name, "b");
        assert_eq!(detail.path, None, "a folder row carries no path");

        // The popup is modal: navigation and `/` do not leak through.
        app.handle_key(key(KeyCode::Char('j')), &tx);
        app.handle_key(key(KeyCode::Char('/')), &tx);
        assert!(!app.search_input_open());
        assert_eq!(app.asset_cursor(), 1, "the grid cursor stays put");

        // Esc closes it; q quits from it, like every other modal.
        app.handle_key(key(KeyCode::Esc), &tx);
        assert!(app.detail().is_none());
        app.handle_key(key(KeyCode::Char('d')), &tx);
        assert!(app.handle_key(key(KeyCode::Char('q')), &tx));
    }

    #[test]
    fn d_opens_the_details_popup_from_the_search_results() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.run_search("rivet".to_string(), &tx);
        app.search_rows = vec![search_row("a"), search_row("b")];
        app.search_loading = false;
        app.search_cursor = 1;

        // The popup shows the row under the search cursor, path and all.
        app.handle_key(key(KeyCode::Char('d')), &tx);
        let detail = app.detail().expect("the popup is open");
        assert_eq!(detail.name, "b");
        assert_eq!(detail.path.as_deref(), Some("/fixtures/b.glb"));

        // The results window stays open behind the popup: Esc closes the
        // popup, not the window.
        assert!(app.search_results_open());
        app.handle_key(key(KeyCode::Esc), &tx);
        assert!(app.detail().is_none());
        assert!(app.search_results_open());
    }

    #[test]
    fn d_does_nothing_without_an_asset_to_show() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        // No assets are loaded, so there is nothing to show — and the status
        // line says so instead of the press going unanswered.
        app.handle_key(key(KeyCode::Char('d')), &tx);
        assert!(app.detail().is_none());
        assert_eq!(app.status(), "Select an asset in the folder grid first");
    }

    #[test]
    fn d_and_m_work_from_either_pane() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.focus = Focus::Tree;
        app.assets = vec![geo_asset("rivet")];

        // The folder grid's selection is on screen whichever pane has focus:
        // `d` opens the popup and `m` the threshold box from the tree pane.
        app.handle_key(key(KeyCode::Char('d')), &tx);
        assert!(app.detail().is_some());
        app.handle_key(key(KeyCode::Esc), &tx);
        app.handle_key(key(KeyCode::Char('m')), &tx);
        assert!(app.geo_input_open());
    }

    #[test]
    fn y_copies_without_closing_the_popup() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;
        app.assets = vec![asset("a")];
        app.handle_key(key(KeyCode::Char('d')), &tx);
        // The clipboard may not exist in the test environment (a headless
        // runner has none); either way the popup stays open and the status
        // line reports the outcome.
        app.handle_key(key(KeyCode::Char('y')), &tx);
        assert!(app.detail().is_some());
        assert!(
            app.status().starts_with("Copied") || app.status().starts_with("Copy failed"),
            "the status reports the copy: {}",
            app.status()
        );
    }

    #[test]
    fn mouse_is_ignored_while_the_details_popup_is_open() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;
        app.assets = vec![asset("a"), asset("b")];
        app.handle_key(key(KeyCode::Char('d')), &tx);
        let area = Rect::new(0, 0, 120, 40);
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        let ui = UiState::default();

        // A click underneath does nothing while the popup is open.
        let cursor = app.cursor();
        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 5, tree_area.y + 2),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.cursor(), cursor);
        assert!(app.detail().is_some());
    }

    /// An asset with a real UUID, for the geometric tests.
    fn geo_asset(name: &str) -> AssetRow {
        let mut row = asset(name);
        row.uuid = "0d9ff1e6-1234-5678-9abc-def012345678".to_string();
        row
    }

    const GEO_UUID: &str = "0d9ff1e6-1234-5678-9abc-def012345678";

    #[test]
    fn m_opens_the_threshold_box_prefilled_with_eighty() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;
        app.assets = vec![geo_asset("rivet")];

        // `m` opens the box for the asset under the cursor, pre-filled with
        // the CLI's own default.
        app.handle_key(key(KeyCode::Char('m')), &tx);
        assert!(app.geo_input_open());
        assert_eq!(app.threshold_text(), "80");

        // The folder grid's selection is on screen whichever pane has focus:
        // `m` opens the box from the tree pane too.
        app.handle_key(key(KeyCode::Esc), &tx);
        app.focus = Focus::Tree;
        app.handle_key(key(KeyCode::Char('m')), &tx);
        assert!(app.geo_input_open());
    }

    #[test]
    fn the_threshold_box_runs_the_geometric_search() {
        let mut app = loaded_app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;
        app.assets = vec![geo_asset("rivet")];

        app.handle_key(key(KeyCode::Char('m')), &tx);
        // Clear the pre-filled 80 and type a threshold of our own.
        app.handle_key(key(KeyCode::Backspace), &tx);
        app.handle_key(key(KeyCode::Backspace), &tx);
        for ch in "87.5".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);

        // The box closes and the results window opens, spinning.
        assert!(!app.geo_input_open());
        assert!(app.search_results_open());
        assert!(app.search_geometric());
        assert!(app.search_loading());
        match rx.try_recv() {
            Ok(ApiCommand::GeometricSearch {
                asset_uuid,
                threshold,
            }) => {
                assert_eq!(asset_uuid.to_string(), GEO_UUID);
                assert_eq!(threshold, 87.5);
            }
            other => panic!("expected GeometricSearch, got {other:?}"),
        }
    }

    #[test]
    fn the_threshold_box_rejects_a_bad_threshold() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;
        app.assets = vec![geo_asset("rivet")];

        // A threshold that is not a number says so and keeps the box open.
        app.handle_key(key(KeyCode::Char('m')), &tx);
        for ch in "abc".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        assert!(app.geo_input_open());
        assert_eq!(app.status(), "Threshold must be a number from 0 to 100");
        assert!(!app.search_results_open());

        // Neither does one out of range.
        for _ in 0..5 {
            app.handle_key(key(KeyCode::Backspace), &tx);
        }
        for ch in "999".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        assert!(app.geo_input_open());
        assert!(!app.search_results_open());
    }

    #[test]
    fn esc_cancels_the_threshold_box_without_searching() {
        let mut app = loaded_app();
        let (tx, rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;
        app.assets = vec![geo_asset("rivet")];

        app.handle_key(key(KeyCode::Char('m')), &tx);
        app.handle_key(key(KeyCode::Esc), &tx);
        assert!(!app.geo_input_open());
        assert!(!app.search_results_open());
        assert!(rx.is_empty());
    }

    #[test]
    fn geometric_results_fold_in_and_stale_ones_are_discarded() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;
        app.assets = vec![geo_asset("rivet")];
        app.handle_key(key(KeyCode::Char('m')), &tx);
        app.handle_key(key(KeyCode::Enter), &tx); // run with the pre-filled 80
        let uuid = Uuid::parse_str(GEO_UUID).unwrap();

        // A result for a different reference is discarded.
        app.handle_msg(UiMsg::GeometricResults {
            asset_uuid: Uuid::new_v4(),
            threshold: 80.0,
            rows: vec![search_row("stale")],
        });
        assert!(app.search_rows().is_empty());
        // So is one for a different threshold of the same reference.
        app.handle_msg(UiMsg::GeometricResults {
            asset_uuid: uuid,
            threshold: 90.0,
            rows: vec![search_row("stale")],
        });
        assert!(app.search_rows().is_empty());

        // The one for the reference on screen lands.
        app.handle_msg(UiMsg::GeometricResults {
            asset_uuid: uuid,
            threshold: 80.0,
            rows: vec![search_row("hit")],
        });
        assert_eq!(app.search_rows().len(), 1);
        assert!(!app.search_loading());
        assert_eq!(app.status(), "1 similar parts");
    }

    #[test]
    fn r_reruns_the_geometric_search_with_its_reference() {
        let mut app = loaded_app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;
        app.assets = vec![geo_asset("rivet")];
        app.handle_key(key(KeyCode::Char('m')), &tx);
        app.handle_key(key(KeyCode::Enter), &tx);
        rx.try_recv().ok(); // discard the GeometricSearch the run sent
        let uuid = Uuid::parse_str(GEO_UUID).unwrap();

        // `r` in the window runs it again, reference and threshold and all.
        app.handle_key(key(KeyCode::Char('r')), &tx);
        match rx.try_recv() {
            Ok(ApiCommand::GeometricSearch {
                asset_uuid,
                threshold,
            }) => {
                assert_eq!(asset_uuid, uuid);
                assert_eq!(threshold, 80.0);
            }
            other => panic!("expected GeometricSearch, got {other:?}"),
        }
    }

    #[test]
    fn m_from_the_search_window_uses_the_row_under_the_cursor() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.run_search("rivet".to_string(), &tx);
        app.search_rows = vec![search_row("a")];
        app.search_loading = false;

        // `m` inside the window references the row under the search cursor.
        app.handle_key(key(KeyCode::Char('m')), &tx);
        assert!(app.geo_input_open());
        assert_eq!(app.threshold_text(), "80");
        assert_eq!(app.geo_reference_name(), Some("a"));
    }

    #[test]
    fn a_text_search_replaces_the_geometric_window() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;
        app.assets = vec![geo_asset("rivet")];
        app.handle_key(key(KeyCode::Char('m')), &tx);
        app.handle_key(key(KeyCode::Enter), &tx);
        assert!(app.search_geometric());

        // A text search takes the window back: no Similarity column, and a
        // text result that arrives meanwhile is no longer folded in.
        app.handle_key(key(KeyCode::Esc), &tx); // close the geometric window
        app.handle_key(key(KeyCode::Char('/')), &tx);
        for ch in "riv".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        assert!(!app.search_geometric());
        assert!(app.search_results_open());
    }

    #[test]
    fn mouse_is_ignored_while_the_threshold_box_is_open() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;
        app.assets = vec![geo_asset("rivet")];
        app.handle_key(key(KeyCode::Char('m')), &tx);
        let area = Rect::new(0, 0, 120, 40);
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        let ui = UiState::default();

        let cursor = app.cursor();
        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 5, tree_area.y + 2),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.cursor(), cursor);
        assert!(app.geo_input_open());
    }

    #[test]
    fn the_question_mark_opens_and_closes_the_help_pane() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();

        // `?` opens the help pane.
        app.handle_key(key(KeyCode::Char('?')), &tx);
        assert!(app.help_open());

        // `?` closes it again.
        app.handle_key(key(KeyCode::Char('?')), &tx);
        assert!(!app.help_open());

        // So does Esc.
        app.handle_key(key(KeyCode::Char('?')), &tx);
        app.handle_key(key(KeyCode::Esc), &tx);
        assert!(!app.help_open());

        // q quits from it, like from every other surface.
        app.handle_key(key(KeyCode::Char('?')), &tx);
        assert!(app.handle_key(key(KeyCode::Char('q')), &tx));
    }

    #[test]
    fn the_help_pane_is_modal_over_the_popups_and_windows() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.focus = Focus::Assets;
        app.assets = vec![geo_asset("rivet")];

        // The details popup is open; `?` opens the help pane over it, and the
        // popup stays open behind.
        app.handle_key(key(KeyCode::Char('d')), &tx);
        assert!(app.detail().is_some());
        app.handle_key(key(KeyCode::Char('?')), &tx);
        assert!(app.help_open());
        assert!(app.detail().is_some());
        // Closing the help pane leaves the popup where it was.
        app.handle_key(key(KeyCode::Esc), &tx);
        assert!(!app.help_open());
        assert!(app.detail().is_some());

        // The search results window takes `?` too.
        app.handle_key(key(KeyCode::Esc), &tx); // close the popup
        app.run_search("rivet".to_string(), &tx);
        app.handle_key(key(KeyCode::Char('?')), &tx);
        assert!(app.help_open());
        assert!(app.search_results_open());
    }

    #[test]
    fn the_question_mark_types_into_the_boxes_instead_of_opening_help() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();

        // The search input box types every key, `?` included.
        app.handle_key(key(KeyCode::Char('/')), &tx);
        app.handle_key(key(KeyCode::Char('?')), &tx);
        assert!(!app.help_open());
        assert!(app.search_text().contains('?'));

        // So does the threshold box.
        app.handle_key(key(KeyCode::Esc), &tx); // cancel the search box
        app.focus = Focus::Assets;
        app.assets = vec![geo_asset("rivet")];
        app.handle_key(key(KeyCode::Char('m')), &tx);
        for _ in 0..5 {
            app.handle_key(key(KeyCode::Backspace), &tx);
        }
        app.handle_key(key(KeyCode::Char('?')), &tx);
        assert!(!app.help_open());
        assert!(app.threshold_text().contains('?'));
    }

    #[test]
    fn mouse_is_ignored_while_the_help_pane_is_open() {
        let mut app = loaded_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        app.handle_key(key(KeyCode::Char('?')), &tx);
        let area = Rect::new(0, 0, 120, 40);
        let (tree_area, _) = pane_areas(area, app.tree_percent());
        let ui = UiState::default();

        let cursor = app.cursor();
        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 5, tree_area.y + 2),
            area,
            &ui,
            &tx,
        );
        assert_eq!(app.cursor(), cursor);
        assert!(app.help_open());
    }

    // ----- the environment picker -----

    use crate::test_support::{PICKER_CONFIG, with_temp_config};

    const BETA_TENANT: &str = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
    const OTHER_TENANT: &str = "cccccccc-cccc-cccc-cccc-cccccccccccc";

    /// A tenant row for the picker tests.
    fn tenant(uuid: &str, name: &str, display: &str) -> TenantRow {
        TenantRow {
            uuid: Uuid::parse_str(uuid).expect("valid uuid"),
            name: name.to_string(),
            display: display.to_string(),
        }
    }

    #[test]
    fn the_environment_picker_opens_and_lists_the_environments() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);

            assert!(app.picker_open());
            assert_eq!(app.picker_stage(), PickerStage::Environments);
            let names: Vec<&str> = app
                .picker_envs()
                .iter()
                .map(|row| row.name.as_str())
                .collect();
            assert_eq!(names, vec!["alpha", "beta"]);
            // The active environment starts under the cursor.
            let cursor = app.picker_envs()[app.picker_env_cursor()].clone();
            assert_eq!(cursor.name, "beta");
            assert!(cursor.is_active);
            assert_eq!(
                cursor.remembered_tenant,
                Some(Uuid::parse_str(BETA_TENANT).unwrap())
            );
        });
    }

    #[test]
    fn selecting_an_environment_asks_for_its_tenants() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, mut rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            // The cursor is on `beta`; Enter fetches its tenants.
            app.handle_key(key(KeyCode::Enter), &tx);

            assert_eq!(app.picker_stage(), PickerStage::Tenants);
            assert_eq!(app.picker_env().unwrap(), "beta");
            assert!(app.picker_tenants_loading());
            assert_eq!(
                app.picker_remembered_tenant(),
                Some(Uuid::parse_str(BETA_TENANT).unwrap())
            );
            match rx.try_recv() {
                Ok(ApiCommand::ListTenantsForEnv(env)) => assert_eq!(env, "beta"),
                other => panic!("expected ListTenantsForEnv(beta), got {other:?}"),
            }
        });
    }

    #[test]
    fn the_tenants_arrive_and_the_remembered_one_starts_under_the_cursor() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            app.handle_key(key(KeyCode::Enter), &tx);
            // The remembered tenant is second in the list: the cursor lands on
            // it, not on the first row.
            app.handle_msg(UiMsg::TenantsForEnv {
                env: "beta".to_string(),
                tenants: vec![
                    tenant(OTHER_TENANT, "other", "Other Tenant"),
                    tenant(BETA_TENANT, "demo-1", "Demo Tenant"),
                ],
            });

            assert!(!app.picker_tenants_loading());
            assert_eq!(app.picker_tenants().len(), 2);
            assert_eq!(
                app.picker_tenants()[app.picker_tenant_cursor()].uuid,
                Uuid::parse_str(BETA_TENANT).unwrap()
            );
        });
    }

    #[test]
    fn selecting_a_tenant_switches_and_closes_the_picker() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, mut rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            app.handle_key(key(KeyCode::Enter), &tx);
            app.handle_msg(UiMsg::TenantsForEnv {
                env: "beta".to_string(),
                tenants: vec![tenant(BETA_TENANT, "demo-1", "Demo Tenant")],
            });
            // The cursor is on the only tenant; Enter switches to it.
            app.handle_key(key(KeyCode::Enter), &tx);

            assert!(!app.picker_open());
            // The first command fetched the tenants; the second switches.
            match rx.try_recv() {
                Ok(ApiCommand::ListTenantsForEnv(_)) => {}
                other => panic!("expected ListTenantsForEnv, got {other:?}"),
            }
            match rx.try_recv() {
                Ok(ApiCommand::SwitchTo {
                    env,
                    tenant_uuid,
                    tenant_name,
                    tenant_display,
                }) => {
                    assert_eq!(env, "beta");
                    assert_eq!(tenant_uuid, Uuid::parse_str(BETA_TENANT).unwrap());
                    assert_eq!(tenant_name, "demo-1");
                    assert_eq!(tenant_display, "Demo Tenant");
                }
                other => panic!("expected SwitchTo, got {other:?}"),
            }
        });
    }

    #[test]
    fn esc_walks_back_through_the_picker() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            app.handle_key(key(KeyCode::Enter), &tx);
            assert_eq!(app.picker_stage(), PickerStage::Tenants);
            // Esc returns to the environment stage...
            app.handle_key(key(KeyCode::Esc), &tx);
            assert_eq!(app.picker_stage(), PickerStage::Environments);
            assert!(app.picker_open());
            // ...and Esc again closes the picker.
            app.handle_key(key(KeyCode::Esc), &tx);
            assert!(!app.picker_open());
        });
    }

    #[test]
    fn a_missing_tenant_opens_the_picker_by_itself() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();

            app.handle_msg(UiMsg::NeedTenant);

            assert!(app.picker_open());
            assert_eq!(app.picker_stage(), PickerStage::Environments);
            assert_eq!(app.picker_envs().len(), 2);
        });
    }

    #[test]
    fn a_stale_tenant_result_is_discarded() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            app.handle_key(key(KeyCode::Enter), &tx);
            // A result for an environment the picker has moved on from is
            // dropped: go back to the environment stage, then deliver it.
            app.handle_key(key(KeyCode::Esc), &tx);
            app.handle_msg(UiMsg::TenantsForEnv {
                env: "beta".to_string(),
                tenants: vec![tenant(BETA_TENANT, "demo-1", "Demo Tenant")],
            });

            assert!(app.picker_tenants().is_empty());
            assert!(!app.picker_tenants_loading());
        });
    }

    // ----- signing in -----

    #[test]
    fn sign_in_required_opens_the_modal_by_itself() {
        let mut app = App::new();
        app.handle_msg(UiMsg::SignInRequired {
            reason: "Could not connect to Physna: no credentials".to_string(),
            env: "shared".to_string(),
        });

        // The modal opens with the environment and the reason it needs a
        // sign-in, at the first field.
        let modal = app.sign_in().expect("the modal is open");
        assert_eq!(modal.env.as_deref(), Some("shared"));
        assert_eq!(
            modal.reason.as_deref(),
            Some("Could not connect to Physna: no credentials")
        );
        assert_eq!(modal.step, SignInStep::ClientId);
        // Nothing is in flight: the worker waits for the user.
        assert!(!app.request_in_flight());
    }

    #[test]
    fn tenant_list_needs_sign_in_opens_the_modal_over_the_picker() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            app.handle_key(key(KeyCode::Enter), &tx); // `beta`'s tenants load
            app.handle_msg(UiMsg::TenantListNeedsSignIn {
                env: "beta".to_string(),
            });

            // The picker stops its spinner and says why; the modal opens over
            // it, targeting the environment it was listing.
            assert!(!app.picker_tenants_loading());
            assert!(app.picker_error().is_some());
            assert!(app.picker_open());
            let modal = app.sign_in().expect("the modal is open");
            assert_eq!(modal.env.as_deref(), Some("beta"));
        });
    }

    #[test]
    fn signed_in_closes_the_modal_and_the_picker_and_reconnects() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            app.handle_key(key(KeyCode::Enter), &tx);
            app.handle_msg(UiMsg::TenantListNeedsSignIn {
                env: "beta".to_string(),
            });
            app.handle_msg(UiMsg::SignedIn {
                env: "beta".to_string(),
            });

            // The modal and the picker close; the header carries the wait.
            assert!(app.sign_in().is_none());
            assert!(!app.picker_open());
            assert!(app.request_in_flight());
        });
    }

    #[test]
    fn sign_in_failed_keeps_the_modal_open_with_the_message() {
        let mut app = App::new();
        app.handle_msg(UiMsg::SignInRequired {
            reason: "no credentials".to_string(),
            env: "shared".to_string(),
        });
        let (tx, _rx) = mpsc::unbounded_channel();

        // Type both fields and submit, then the sign-in fails.
        for ch in "id".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        for ch in "secret".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        app.handle_msg(UiMsg::SignInFailed {
            message: "Could not sign in: invalid_client".to_string(),
        });

        // The modal stays open with the message in place of the explanation.
        let modal = app.sign_in().expect("the modal stays open");
        assert_eq!(
            modal.error.as_deref(),
            Some("Could not sign in: invalid_client")
        );
        assert!(!modal.submitting);
        assert!(!app.request_in_flight());
    }

    #[test]
    fn the_sign_in_modal_walks_its_fields_and_submits() {
        let mut app = App::new();
        app.handle_msg(UiMsg::SignInRequired {
            reason: "no credentials".to_string(),
            env: "shared".to_string(),
        });
        let (tx, mut rx) = mpsc::unbounded_channel();

        // Type the client id; Enter advances to the secret.
        for ch in "myid".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        assert_eq!(app.sign_in().unwrap().client_id, "myid");
        app.handle_key(key(KeyCode::Enter), &tx);
        assert_eq!(app.sign_in().unwrap().step, SignInStep::ClientSecret);

        // Type the secret; Enter submits the command.
        for ch in "s3cret".chars() {
            app.handle_key(key(KeyCode::Char(ch)), &tx);
        }
        app.handle_key(key(KeyCode::Enter), &tx);
        match rx.try_recv() {
            Ok(ApiCommand::SignIn {
                client_id,
                client_secret,
                env,
            }) => {
                assert_eq!(client_id, "myid");
                assert_eq!(client_secret, "s3cret");
                assert_eq!(env.as_deref(), Some("shared"));
            }
            other => panic!("expected SignIn, got {other:?}"),
        }

        // While submitting every other key is ignored, and the fields keep
        // what was typed.
        assert!(app.sign_in().unwrap().submitting);
        app.handle_key(key(KeyCode::Char('x')), &tx);
        app.handle_key(key(KeyCode::Backspace), &tx);
        assert!(app.sign_in().unwrap().submitting);
        assert_eq!(app.sign_in().unwrap().client_secret, "s3cret");
    }

    #[test]
    fn esc_steps_back_and_cancels_the_sign_in_modal() {
        let mut app = App::new();
        let (tx, _rx) = mpsc::unbounded_channel();

        // Esc from the client id cancels (closes) the modal.
        app.handle_msg(UiMsg::SignInRequired {
            reason: "no credentials".to_string(),
            env: "shared".to_string(),
        });
        app.handle_key(key(KeyCode::Esc), &tx);
        assert!(app.sign_in().is_none());

        // With a client id typed, Enter advances; Esc steps back to it, and
        // the typed text is kept.
        app.handle_msg(UiMsg::SignInRequired {
            reason: "no credentials".to_string(),
            env: "shared".to_string(),
        });
        app.handle_key(key(KeyCode::Char('i')), &tx);
        app.handle_key(key(KeyCode::Char('d')), &tx);
        app.handle_key(key(KeyCode::Enter), &tx);
        assert_eq!(app.sign_in().unwrap().step, SignInStep::ClientSecret);
        app.handle_key(key(KeyCode::Esc), &tx);
        assert_eq!(app.sign_in().unwrap().step, SignInStep::ClientId);
        assert_eq!(app.sign_in().unwrap().client_id, "id");
    }

    #[test]
    fn an_empty_sign_in_field_is_refused() {
        let mut app = App::new();
        app.handle_msg(UiMsg::SignInRequired {
            reason: "no credentials".to_string(),
            env: "shared".to_string(),
        });
        let (tx, _rx) = mpsc::unbounded_channel();

        // Enter on the empty client id refuses and stays on the field.
        app.handle_key(key(KeyCode::Enter), &tx);
        let modal = app.sign_in().unwrap();
        assert_eq!(modal.step, SignInStep::ClientId);
        assert!(modal.error.is_some());
    }

    #[test]
    fn ctrl_c_quits_from_the_sign_in_modal() {
        let mut app = App::new();
        app.handle_msg(UiMsg::SignInRequired {
            reason: "no credentials".to_string(),
            env: "shared".to_string(),
        });
        let (tx, _rx) = mpsc::unbounded_channel();

        let quit = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(app.handle_key(quit, &tx));
    }

    #[test]
    fn the_error_overlay_l_opens_the_sign_in_modal() {
        let mut app = loaded_app();
        app.handle_msg(UiMsg::Error {
            operation: ErrorOperation::ListingAssets,
            message: "connection reset".to_string(),
        });
        let (tx, _rx) = mpsc::unbounded_channel();

        // `l` on the error overlay closes it and opens the sign-in modal.
        app.handle_key(key(KeyCode::Char('l')), &tx);
        assert!(!app.error_overlay_open());
        assert!(app.sign_in().is_some());
        // The failure stays in state, so `r` can still retry it.
        assert!(app.error().is_some());
    }

    // ----- managing environments (add / remove) -----

    #[test]
    fn the_add_wizard_opens_from_the_picker_and_walks_its_fields() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            // `a` opens the add wizard at the name field.
            app.handle_key(key(KeyCode::Char('a')), &tx);
            match app.picker_dialog() {
                Some(PickerDialog::Add(wizard)) => {
                    assert_eq!(wizard.step, AddStep::Name);
                    assert_eq!(wizard.name, "");
                    // The URLs start at PCLI2's own defaults.
                    assert!(wizard.api_base_url.starts_with("https://"));
                    assert!(wizard.ui_base_url.starts_with("https://"));
                    assert!(wizard.auth_base_url.starts_with("https://"));
                }
                other => panic!("expected the add wizard, got {other:?}"),
            }
            // The picker is still open behind the wizard.
            assert!(app.picker_open());

            // Type a name and advance to the API URL field.
            for ch in "gamma".chars() {
                app.handle_key(key(KeyCode::Char(ch)), &tx);
            }
            app.handle_key(key(KeyCode::Enter), &tx);
            match app.picker_dialog() {
                Some(PickerDialog::Add(wizard)) => {
                    assert_eq!(wizard.step, AddStep::ApiUrl);
                    assert_eq!(wizard.name, "gamma");
                }
                other => panic!("expected the add wizard, got {other:?}"),
            }
            // Esc steps back to the name field.
            app.handle_key(key(KeyCode::Esc), &tx);
            match app.picker_dialog() {
                Some(PickerDialog::Add(wizard)) => {
                    assert_eq!(wizard.step, AddStep::Name);
                    assert_eq!(wizard.name, "gamma");
                }
                other => panic!("expected the add wizard, got {other:?}"),
            }
        });
    }

    #[test]
    fn the_add_wizard_rejects_an_empty_name() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            app.handle_key(key(KeyCode::Char('a')), &tx);
            // Enter on the empty name says so and stays on the field.
            app.handle_key(key(KeyCode::Enter), &tx);
            match app.picker_dialog() {
                Some(PickerDialog::Add(wizard)) => {
                    assert_eq!(wizard.step, AddStep::Name);
                    assert!(wizard.error.is_some());
                }
                other => panic!("expected the add wizard, got {other:?}"),
            }
            // The next keypress clears the message.
            app.handle_key(key(KeyCode::Char('g')), &tx);
            match app.picker_dialog() {
                Some(PickerDialog::Add(wizard)) => {
                    assert_eq!(wizard.name, "g");
                    assert!(wizard.error.is_none());
                }
                other => panic!("expected the add wizard, got {other:?}"),
            }
        });
    }

    #[test]
    fn the_add_wizard_rejects_a_name_that_is_taken() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            app.handle_key(key(KeyCode::Char('a')), &tx);
            // `alpha` is already configured.
            for ch in "alpha".chars() {
                app.handle_key(key(KeyCode::Char(ch)), &tx);
            }
            app.handle_key(key(KeyCode::Enter), &tx);
            match app.picker_dialog() {
                Some(PickerDialog::Add(wizard)) => {
                    assert_eq!(wizard.step, AddStep::Name);
                    assert!(wizard.error.is_some());
                }
                other => panic!("expected the add wizard, got {other:?}"),
            }
        });
    }

    #[test]
    fn the_add_wizard_submits_the_environment() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, mut rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            app.handle_key(key(KeyCode::Char('a')), &tx);
            for ch in "gamma".chars() {
                app.handle_key(key(KeyCode::Char(ch)), &tx);
            }
            // Accept the default URLs: Enter through the three URL fields, then
            // the last Enter submits.
            app.handle_key(key(KeyCode::Enter), &tx); // name -> api
            app.handle_key(key(KeyCode::Enter), &tx); // api -> ui
            app.handle_key(key(KeyCode::Enter), &tx); // ui -> auth
            app.handle_key(key(KeyCode::Enter), &tx); // auth -> submit

            match rx.try_recv() {
                Ok(ApiCommand::AddEnvironment {
                    name,
                    api_base_url,
                    ui_base_url,
                    auth_base_url,
                }) => {
                    assert_eq!(name, "gamma");
                    assert!(api_base_url.starts_with("https://"));
                    assert!(ui_base_url.starts_with("https://"));
                    assert!(auth_base_url.starts_with("https://"));
                }
                other => panic!("expected AddEnvironment, got {other:?}"),
            }
            // The wizard closed and the wait is on; the picker is still open.
            assert!(app.picker_dialog().is_none());
            assert!(app.picker_open());
            assert_eq!(app.status(), "Adding environment gamma...");
        });
    }

    #[test]
    fn the_delete_confirmation_opens_and_deletes() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, mut rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            // The cursor is on `beta` (the active one); `d` opens the
            // confirmation for it.
            app.handle_key(key(KeyCode::Char('d')), &tx);
            match app.picker_dialog() {
                Some(PickerDialog::Delete(name)) => assert_eq!(name, "beta"),
                other => panic!("expected the delete confirmation, got {other:?}"),
            }
            // `y` deletes.
            app.handle_key(key(KeyCode::Char('y')), &tx);

            match rx.try_recv() {
                Ok(ApiCommand::RemoveEnvironment(name)) => assert_eq!(name, "beta"),
                other => panic!("expected RemoveEnvironment, got {other:?}"),
            }
            assert!(app.picker_dialog().is_none());
            assert!(app.picker_open());
            assert_eq!(app.status(), "Removing environment beta...");
        });
    }

    #[test]
    fn the_delete_confirmation_cancels_on_esc() {
        with_temp_config(PICKER_CONFIG, || {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('E')), &tx);
            app.handle_key(key(KeyCode::Char('d')), &tx);
            assert!(app.picker_dialog().is_some());
            // Esc cancels: the confirmation closes, the picker stays open.
            app.handle_key(key(KeyCode::Esc), &tx);
            assert!(app.picker_dialog().is_none());
            assert!(app.picker_open());
        });
    }

    #[test]
    fn environment_added_lists_and_focuses_the_new_environment() {
        // The worker writes the new environment to the configuration; this
        // fixture stands in for that write so the picker's refresh has it to
        // read. The refresh re-reads the configuration and puts the new
        // environment under the cursor.
        with_temp_config(
            r#"active_environment: beta
environments:
  alpha:
    api_base_url: https://alpha-api.example/v3
  beta:
    api_base_url: https://beta-api.example/v3
  gamma:
    api_base_url: https://gamma-api.example/v3
"#,
            || {
                let mut app = App::new();
                let (tx, _rx) = mpsc::unbounded_channel();

                app.handle_key(key(KeyCode::Char('E')), &tx);
                app.handle_msg(UiMsg::EnvironmentAdded {
                    name: "gamma".to_string(),
                });

                let names: Vec<&str> = app
                    .picker_envs()
                    .iter()
                    .map(|row| row.name.as_str())
                    .collect();
                assert_eq!(names, vec!["alpha", "beta", "gamma"]);
                assert_eq!(app.picker_envs()[app.picker_env_cursor()].name, "gamma");
                assert_eq!(app.status(), "Added environment gamma.");
            },
        );
    }

    #[test]
    fn environment_removed_refreshes_the_pickers_list() {
        // The worker removes the environment from the configuration; this
        // fixture stands in for that write (beta is already gone). The refresh
        // re-reads the configuration and keeps the cursor in range.
        with_temp_config(
            r#"active_environment: alpha
environments:
  alpha:
    api_base_url: https://alpha-api.example/v3
"#,
            || {
                let mut app = App::new();
                let (tx, _rx) = mpsc::unbounded_channel();

                app.handle_key(key(KeyCode::Char('E')), &tx);
                // Remove `beta` — it was the active environment.
                app.handle_msg(UiMsg::EnvironmentRemoved {
                    name: "beta".to_string(),
                    was_active: true,
                });

                let names: Vec<&str> = app
                    .picker_envs()
                    .iter()
                    .map(|row| row.name.as_str())
                    .collect();
                assert_eq!(names, vec!["alpha"]);
                assert_eq!(
                    app.status(),
                    "Removed environment beta — pick an environment and tenant to continue."
                );
            },
        );
    }

    // ----- the theme picker -----

    use crate::test_support::with_temp_tui_config;

    #[test]
    fn the_theme_picker_opens_with_the_current_theme_under_the_cursor() {
        with_temp_tui_config(|| {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('t')), &tx);

            assert!(app.theme_picker_open());
            // The default theme is listed first, so it starts under the cursor.
            assert_eq!(app.theme_picker_cursor(), 0);
            assert_eq!(app.theme(), &THEMES[0]);
        });
    }

    #[test]
    fn moving_the_theme_picker_previews_the_theme_live() {
        with_temp_tui_config(|| {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('t')), &tx);
            app.handle_key(key(KeyCode::Char('j')), &tx);

            // The theme under the cursor is worn immediately...
            assert_eq!(app.theme(), &THEMES[1]);
            // ...and `k` walks back to it.
            app.handle_key(key(KeyCode::Char('k')), &tx);
            assert_eq!(app.theme(), &THEMES[0]);
        });
    }

    #[test]
    fn entering_a_theme_keeps_it_and_remembers_it() {
        with_temp_tui_config(|| {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('t')), &tx);
            app.handle_key(key(KeyCode::Char('j')), &tx); // preview the next theme
            app.handle_key(key(KeyCode::Enter), &tx);

            assert!(!app.theme_picker_open());
            assert_eq!(app.theme(), &THEMES[1]);
            assert_eq!(app.status(), format!("Theme: {}", THEMES[1].name));
            // What the next run reads is what this run kept.
            assert_eq!(load_theme(), THEMES[1]);
        });
    }

    #[test]
    fn esc_puts_the_theme_back() {
        with_temp_tui_config(|| {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('t')), &tx);
            app.handle_key(key(KeyCode::Char('j')), &tx); // preview the next theme
            app.handle_key(key(KeyCode::Esc), &tx);

            assert!(!app.theme_picker_open());
            // The abandoned pick leaves the theme it was wearing...
            assert_eq!(app.theme(), &THEMES[0]);
            // ...and remembers nothing.
            assert_eq!(load_theme(), Theme::default());
        });
    }

    #[test]
    fn q_quits_from_the_theme_picker() {
        with_temp_tui_config(|| {
            let mut app = App::new();
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('t')), &tx);
            let quit = app.handle_key(key(KeyCode::Char('q')), &tx);

            assert!(quit);
            assert!(app.should_quit);
        });
    }

    // ----- upload / download (v0.3.0) -----

    /// A fixture directory with known contents for the file picker and download
    /// tests: one subfolder (`inner`) and two files (`alpha.stl`, `beta.stl`).
    /// The picker lists `..`, then `inner`, then `alpha.stl`, then `beta.stl`
    /// (folders before files, each alphabetically). Returns the directory's
    /// path; the caller is responsible for removing it.
    fn upload_fixture() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pcli2-tui-upload-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("inner")).expect("create the subfolder");
        std::fs::write(dir.join("beta.stl"), b"beta").expect("write beta.stl");
        std::fs::write(dir.join("alpha.stl"), b"alpha").expect("write alpha.stl");
        dir
    }

    /// Runs `body` with the TUI's download directory pointed at a fresh
    /// [`upload_fixture`], so the file picker and the download destination are
    /// both hermetic. The fixture is removed afterwards.
    fn with_upload_env(body: impl FnOnce(PathBuf)) {
        let dir = upload_fixture();
        with_temp_tui_config(|| {
            // Point the TUI's download directory at the fixture.
            let config_dir = std::env::var("PCLI2_TUI_CONFIG_DIR").expect("the config dir");
            std::fs::write(
                std::path::Path::new(&config_dir).join("config.yml"),
                format!("download_dir: {}\n", dir.display()),
            )
            .expect("write the TUI config");
            body(dir.clone());
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_dest_returns_the_name_when_it_is_free() {
        let dir = upload_fixture();
        // Nothing in the fixture is named `widget.stl`, so it is the free name.
        let dest = unique_dest(&dir, "widget.stl");
        assert_eq!(dest, dir.join("widget.stl"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_dest_numbers_a_taken_name() {
        let dir = upload_fixture();
        // `alpha.stl` exists, so the next free name is `alpha (1).stl`.
        let dest = unique_dest(&dir, "alpha.stl");
        assert_eq!(dest, dir.join("alpha (1).stl"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_dest_inserts_the_number_before_the_extension() {
        let dir = upload_fixture();
        // `alpha.stl` and `alpha (1).stl` are both taken, so the next is
        // `alpha (2).stl` — the number goes before the extension, not after it.
        std::fs::write(dir.join("alpha (1).stl"), b"x").expect("write alpha (1).stl");
        let dest = unique_dest(&dir, "alpha.stl");
        assert_eq!(dest, dir.join("alpha (2).stl"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_dest_treats_an_in_flight_part_file_as_taken() {
        let dir = upload_fixture();
        // PCLI2 streams a download into `<name>.part` and renames it into place
        // only once it has arrived whole, so a transfer in flight holds the name
        // too: `beta.stl.part` makes `beta.stl` taken.
        std::fs::write(dir.join("beta.stl.part"), b"partial").expect("write the part file");
        let dest = unique_dest(&dir, "beta.stl");
        assert_eq!(dest, dir.join("beta (1).stl"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_dest_handles_a_name_without_an_extension() {
        let dir = upload_fixture();
        // A name with no dot is numbered as a whole: `inner` is a folder, so it
        // is taken, and the next free name is `inner (1)`.
        let dest = unique_dest(&dir, "inner");
        assert_eq!(dest, dir.join("inner (1)"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_file_picker_opens_with_u_when_a_folder_is_open() {
        with_upload_env(|dir| {
            let mut app = App::new();
            app.assets_folder = Some(Some(Uuid::new_v4()));
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('u')), &tx);

            assert!(app.file_picker_open());
            let picker = app.file_picker().expect("the picker");
            assert_eq!(picker.dir, dir);
            assert!(picker.error.is_none());
        });
    }

    #[test]
    fn the_file_picker_is_refused_without_an_open_folder() {
        with_upload_env(|_dir| {
            let mut app = App::new();
            // No folder open: `assets_folder` is `None`.
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('u')), &tx);

            // The picker does not open; the status line says why.
            assert!(!app.file_picker_open());
            assert!(app.status().contains("Open a folder first"));
        });
    }

    #[test]
    fn the_file_picker_lists_folders_then_files() {
        with_upload_env(|_dir| {
            let mut app = App::new();
            app.assets_folder = Some(Some(Uuid::new_v4()));
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('u')), &tx);

            let picker = app.file_picker().expect("the picker");
            let names: Vec<&str> = picker.entries.iter().map(|e| e.name.as_str()).collect();
            // `..` first (the fixture has a parent), then the folder, then the
            // files, each alphabetically.
            assert_eq!(names, vec!["..", "inner", "alpha.stl", "beta.stl"]);
        });
    }

    #[test]
    fn the_file_picker_walks_down_into_a_folder_and_back_up() {
        with_upload_env(|dir| {
            let mut app = App::new();
            app.assets_folder = Some(Some(Uuid::new_v4()));
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('u')), &tx);
            // Move to the folder (`..` is row 0, `inner` is row 1).
            app.handle_key(key(KeyCode::Char('j')), &tx);
            // Descend into it.
            app.handle_key(key(KeyCode::Enter), &tx);
            let picker = app.file_picker().expect("the picker");
            assert_eq!(picker.dir, dir.join("inner"));
            // Go back up: the cursor lands on the folder it came from.
            app.handle_key(key(KeyCode::Char('h')), &tx);
            let picker = app.file_picker().expect("the picker");
            assert_eq!(picker.dir, dir);
            assert_eq!(
                picker.entries.get(picker.cursor).map(|e| e.name.as_str()),
                Some("inner")
            );
        });
    }

    #[test]
    fn enter_on_a_file_uploads_it() {
        with_upload_env(|dir| {
            let folder = Uuid::new_v4();
            let mut app = App::new();
            app.assets_folder = Some(Some(folder));
            let (tx, mut rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('u')), &tx);
            // Move to the first file: `..` (0), `inner` (1), `alpha.stl` (2).
            app.handle_key(key(KeyCode::Char('j')), &tx);
            app.handle_key(key(KeyCode::Char('j')), &tx);
            app.handle_key(key(KeyCode::Enter), &tx);

            // The picker closes and an upload is queued for the file's folder.
            assert!(!app.file_picker_open());
            assert!(app.request_in_flight());
            match rx.try_recv() {
                Ok(ApiCommand::UploadAsset {
                    file_path,
                    folder_uuid,
                }) => {
                    assert_eq!(file_path, dir.join("alpha.stl"));
                    assert_eq!(folder_uuid, folder);
                }
                other => panic!("expected UploadAsset, got {other:?}"),
            }
        });
    }

    #[test]
    fn an_upload_collision_keeps_the_picker_open() {
        with_upload_env(|_dir| {
            let mut app = App::new();
            app.assets_folder = Some(Some(Uuid::new_v4()));
            // An asset with the same name as the file under the cursor.
            app.assets = vec![asset("alpha.stl")];
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('u')), &tx);
            // Move to `alpha.stl` (row 2) and try to upload it.
            app.handle_key(key(KeyCode::Char('j')), &tx);
            app.handle_key(key(KeyCode::Char('j')), &tx);
            app.handle_key(key(KeyCode::Enter), &tx);

            // The TUI never replaces an existing asset: the picker stays open
            // and the status names the collision.
            assert!(app.file_picker_open());
            assert!(app.status().contains("already exists"));
        });
    }

    #[test]
    fn esc_cancels_the_file_picker() {
        with_upload_env(|_dir| {
            let mut app = App::new();
            app.assets_folder = Some(Some(Uuid::new_v4()));
            let (tx, _rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('u')), &tx);
            assert!(app.file_picker_open());
            app.handle_key(key(KeyCode::Esc), &tx);
            assert!(!app.file_picker_open());
        });
    }

    #[test]
    fn o_downloads_the_selected_asset() {
        with_upload_env(|dir| {
            let mut app = App::new();
            app.assets_folder = Some(Some(Uuid::new_v4()));
            app.assets = vec![asset("widget.stl")];
            app.asset_cursor = 0;
            let (tx, mut rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('o')), &tx);

            assert!(app.request_in_flight());
            match rx.try_recv() {
                Ok(ApiCommand::DownloadAsset { name, dest, .. }) => {
                    assert_eq!(name, "widget.stl");
                    // The destination is in the download directory, under the
                    // asset's name (which is free in the fixture).
                    assert_eq!(dest, dir.join("widget.stl"));
                }
                other => panic!("expected DownloadAsset, got {other:?}"),
            }
        });
    }

    #[test]
    fn the_download_destination_is_unique() {
        with_upload_env(|dir| {
            let mut app = App::new();
            app.assets_folder = Some(Some(Uuid::new_v4()));
            // An asset whose name matches a file already in the download
            // directory, so the destination is numbered.
            app.assets = vec![asset("alpha.stl")];
            app.asset_cursor = 0;
            let (tx, mut rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('o')), &tx);

            match rx.try_recv() {
                Ok(ApiCommand::DownloadAsset { name, dest, .. }) => {
                    assert_eq!(name, "alpha.stl");
                    assert_eq!(dest, dir.join("alpha (1).stl"));
                }
                other => panic!("expected DownloadAsset, got {other:?}"),
            }
        });
    }

    #[test]
    fn o_downloads_from_the_search_window() {
        with_upload_env(|_dir| {
            let mut app = App::new();
            app.assets_folder = Some(Some(Uuid::new_v4()));
            // The search results window is open, so `o` acts on its cursor.
            app.search_results = true;
            app.search_rows = vec![search_row("gadget.stl")];
            app.search_cursor = 0;
            let (tx, mut rx) = mpsc::unbounded_channel();

            app.handle_key(key(KeyCode::Char('o')), &tx);

            match rx.try_recv() {
                Ok(ApiCommand::DownloadAsset { name, .. }) => {
                    assert_eq!(name, "gadget.stl");
                }
                other => panic!("expected DownloadAsset, got {other:?}"),
            }
        });
    }

    #[test]
    fn r_retries_a_failed_download() {
        with_upload_env(|dir| {
            let mut app = App::new();
            let (tx, mut rx) = mpsc::unbounded_channel();

            // A download failed; remember it, then retry.
            let dest = dir.join("widget.stl");
            app.last_download = Some(("uuid".to_string(), "widget.stl".to_string(), dest.clone()));
            app.handle_msg(UiMsg::Error {
                operation: ErrorOperation::Downloading,
                message: "down".to_string(),
            });
            app.handle_key(key(KeyCode::Char('r')), &tx);

            match rx.try_recv() {
                Ok(ApiCommand::DownloadAsset {
                    uuid,
                    name,
                    dest: d,
                }) => {
                    assert_eq!(uuid, "uuid");
                    assert_eq!(name, "widget.stl");
                    assert_eq!(d, dest);
                }
                other => panic!("expected DownloadAsset, got {other:?}"),
            }
        });
    }

    #[test]
    fn r_retries_a_failed_upload() {
        with_upload_env(|dir| {
            let folder = Uuid::new_v4();
            let mut app = App::new();
            let (tx, mut rx) = mpsc::unbounded_channel();

            // An upload failed; remember it, then retry.
            let file = dir.join("alpha.stl");
            app.last_upload = Some((file.clone(), folder));
            app.handle_msg(UiMsg::Error {
                operation: ErrorOperation::Uploading,
                message: "down".to_string(),
            });
            app.handle_key(key(KeyCode::Char('r')), &tx);

            match rx.try_recv() {
                Ok(ApiCommand::UploadAsset {
                    file_path,
                    folder_uuid,
                }) => {
                    assert_eq!(file_path, file);
                    assert_eq!(folder_uuid, folder);
                }
                other => panic!("expected UploadAsset, got {other:?}"),
            }
        });
    }

    #[test]
    fn a_download_that_arrives_reports_it() {
        with_upload_env(|dir| {
            let mut app = App::new();

            app.request_in_flight = true;
            let dest = dir.join("widget.stl");
            let follow_up = app.handle_msg(UiMsg::Downloaded {
                name: "widget.stl".to_string(),
                dest: dest.clone(),
                bytes: 1024,
            });

            // The spinner stops, no follow-up is needed, and the status names
            // the asset, its size, and where it landed.
            assert!(!app.request_in_flight());
            assert!(follow_up.is_none());
            assert!(app.status().contains("widget.stl"));
            assert!(app.status().contains("1.0 KB"));
            assert!(app.status().contains(&dest.display().to_string()));
        });
    }

    #[test]
    fn an_upload_that_arrives_refreshes_the_folder() {
        with_upload_env(|_dir| {
            let folder = Uuid::new_v4();
            let mut app = App::new();
            app.assets_folder = Some(Some(folder));

            app.request_in_flight = true;
            let follow_up = app.handle_msg(UiMsg::Uploaded {
                folder: Some(folder),
                name: "alpha.stl".to_string(),
                asset_path: "/alpha.stl".to_string(),
            });

            // The spinner stops and the folder's listing is refreshed so the
            // new asset appears.
            assert!(!app.request_in_flight());
            match follow_up {
                Some(ApiCommand::ListAssets(f)) => assert_eq!(f, Some(folder)),
                other => panic!("expected ListAssets, got {other:?}"),
            }
            assert!(app.status().contains("alpha.stl"));
        });
    }

    #[test]
    fn an_upload_result_for_another_folder_is_discarded() {
        with_upload_env(|_dir| {
            let folder = Uuid::new_v4();
            let mut app = App::new();
            app.assets_folder = Some(Some(folder));

            // The result echoes a different folder, so it no longer matches the
            // one open: it is discarded and no refresh is requested.
            let follow_up = app.handle_msg(UiMsg::Uploaded {
                folder: Some(Uuid::new_v4()),
                name: "alpha.stl".to_string(),
                asset_path: "/alpha.stl".to_string(),
            });

            assert!(follow_up.is_none());
            assert!(app.request_in_flight());
        });
    }
}
