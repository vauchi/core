// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::{Deserialize, Serialize};

mod list;
mod preview;

pub use list::{Item, ListItemAction, ListItemActionKind};
pub(crate) use preview::initials;
pub use preview::{
    Field, FieldRowAction, PreviewVariant, UiFieldVisibility, icon_for_field_type, visibility_label,
};

/// Serde skip-helper: windowing fields are omitted from the wire when
/// zero so unwindowed lists keep the exact pre-windowing JSON shape.
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// An option in a [`Component::Dropdown`].
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DropdownOption {
    pub id: String,
    pub label: String,
}

/// A UI component that core tells frontends to render.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Component {
    Text {
        id: String,
        content: String,
        style: TextStyle,
        /// Spoken label, when it must differ from `content`.
        ///
        /// The projection speaks `content` when this is `None`, which is
        /// right for prose and wrong for anything a screen reader should
        /// not recite — an exchange URL carries a public key, and
        /// `logging-rules.md` already forbids the same material reaching
        /// a log. Same shape as `TextInput`/`ToggleList`, so a screen
        /// supplies accessibility copy rather than the shell deriving it
        /// (ADR-066).
        #[serde(default)]
        a11y: Option<A11y>,
    },
    TextInput {
        id: String,
        label: String,
        value: String,
        placeholder: Option<String>,
        max_length: Option<usize>,
        validation_error: Option<String>,
        input_type: InputType,
        #[serde(default)]
        a11y: Option<A11y>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        info_key: Option<String>,
    },
    ToggleList {
        id: String,
        label: String,
        items: Vec<ToggleItem>,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    FieldList {
        id: String,
        /// Core-resolved section label. Renderers use this verbatim for
        /// native group accessibility; terminal layouts may also show it as
        /// the panel title. An empty value only occurs on legacy payloads.
        #[serde(default)]
        title: String,
        fields: Vec<Field>,
        visibility_mode: VisibilityMode,
        available_scopes: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        row_actions: Vec<FieldRowAction>,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    Preview {
        name: String,
        /// Core-derived avatar initials (first letters of the first two
        /// words of `name`, uppercased). Frontends render this directly in
        /// the initials fallback — never recompute `name.take(1)`
        /// (ADR-021/043 Humble UI).
        initials: String,
        /// Image bytes (WebP). Frontends show this in the circular
        /// header area. Falls back to `initials` when None.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_data: Option<Vec<u8>>,
        /// All fields on the card (raw — retained for backwards compatibility).
        ///
        /// Frontends should render `visible_fields` instead. This field is
        /// kept additive for one binding cycle so consumers can migrate
        /// without an ABI break; a follow-up MR removes it.
        fields: Vec<Field>,
        variants: Vec<PreviewVariant>,
        selected_variant: Option<String>,
        /// Pre-filtered fields to render — what the user actually sees.
        ///
        /// When `selected_variant` is set
        /// and matches a `PreviewVariant`, returns that group's
        /// `visible_fields`. Otherwise returns `fields` filtered to keep only
        /// `Shown` and `Groups` visibility variants. Frontends render this
        /// list directly — no `.filter` over `fields` should appear in view
        /// code (ADR-021/043 Humble UI).
        #[serde(default)]
        visible_fields: Vec<Field>,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    InfoPanel {
        id: String,
        icon: Option<String>,
        title: String,
        items: Vec<InfoItem>,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    /// A list of items rendered in a uniform row layout, with optional
    /// search affordance. Frontends bind on `items`; the renderer doesn't
    /// know what kind of thing is in the list (per ADR-021/043 + Wire
    /// Humble). Engines that want to render lists of any domain emit this
    /// variant with their data mapped to `Vec<Item>`.
    List {
        id: String,
        items: Vec<Item>,
        searchable: bool,
        /// Size of the full filtered set when the emission is windowed;
        /// zero/absent = unwindowed (`items` is the complete set, the
        /// exact pre-windowing wire shape). Windowing keeps multi-MB
        /// emissions off the wire at 10k items
        /// (`2026-06-11-contacts-list-eager-render-anr` Track B).
        #[serde(default, skip_serializing_if = "is_zero")]
        total_count: usize,
        /// Window start within the filtered set (windowed emissions only).
        #[serde(default, skip_serializing_if = "is_zero")]
        offset: usize,
        /// Emitted window length. The renderer dispatches
        /// [`crate::ui::UserAction::ListWindowRequested`] as scrolling
        /// approaches the loaded window's edge.
        #[serde(default, skip_serializing_if = "is_zero")]
        window: usize,
    },
    SettingsGroup {
        id: String,
        label: String,
        items: Vec<SettingsItem>,
    },
    ActionList {
        id: String,
        items: Vec<ActionListItem>,
    },
    /// An `ActionList` drawn as native buttons: a short set of commands
    /// that must read as tappable at a glance (the exchange screen's
    /// switch-camera and cancel beside the camera preview).
    ButtonList {
        id: String,
        items: Vec<ActionListItem>,
    },
    /// A horizontal container — lays its child components out in a single
    /// row. Used to place a camera preview beside its action buttons so a
    /// fixed-layout screen fits the viewport without scrolling
    /// (`2026-06-03-exchange-qr-scan-stability`). The first child flexes;
    /// later children take their natural width.
    Row {
        id: String,
        items: Vec<Component>,
    },
    /// A vertical container — stacks its child components. Sits inside a
    /// `Row` beside a camera preview so status text and buttons share the
    /// preview's height instead of taking lines of their own
    /// (vauchi/private#9).
    Column {
        id: String,
        items: Vec<Component>,
    },
    StatusIndicator {
        id: String,
        icon: Option<String>,
        title: String,
        detail: Option<String>,
        status: Status,
        /// Core-resolved localized badge label for `status`. Frontends
        /// render it verbatim — deriving text from the discriminant is
        /// the W-class leak this field retires
        /// (`2026-07-06-mobile-domain-shell-violations`). Serde default
        /// keeps pre-field payloads deserializable.
        #[serde(default)]
        status_label: String,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    PinInput {
        id: String,
        label: String,
        length: usize,
        filled: usize,
        masked: bool,
        validation_error: Option<String>,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    QrCode {
        id: String,
        data: String,
        /// Pre-rendered opaque animated-QR frames. Each entry is the same
        /// representation as `data` (a raw string the frontend encodes into
        /// one QR), so the renderer draws any frame exactly as it draws the
        /// static `data`. When non-empty the frontend animates through the
        /// frames while the component is mounted; when empty it renders the
        /// single static `data`. Core owns the chunking — the frames are
        /// opaque to the frontend (ADR-044 Amendment 2a: animated QR is
        /// render data, not a frontend behavior).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        frames: Vec<String>,
        mode: QrMode,
        label: Option<String>,
        /// Real-time scan quality for the viewfinder frame indicator.
        /// Only meaningful when `mode` is `Scan`; `None` when `Display`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scan_quality: Option<ScanQuality>,
        /// Where in the component's square a `Display` code is drawn;
        /// `None` is the full square.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placement: Option<vauchi_core::platform::QrPlacement>,
        /// The error-correction level a `Display` code is drawn at; `None`
        /// leaves it to the shell.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_correction: Option<vauchi_core::platform::PresentationQrErrorCorrection>,
        /// The size of a `Display` code's square; `None` is standard.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<vauchi_core::platform::PresentationQrSize>,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    /// Visible inline confirmation choices for irrevocable actions.
    InlineConfirm {
        id: String,
        warning: String,
        /// Core-owned button copy; render verbatim.
        confirm_text: String,
        cancel_text: String,
        /// Opaque action ids the renderer forwards verbatim. A frontend must
        /// never derive these from `id` or button text.
        confirm_action_id: String,
        cancel_action_id: String,
        /// If true, render confirm button in destructive/red style.
        destructive: bool,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    /// A text field that toggles between display and edit mode.
    EditableText {
        id: String,
        label: String,
        value: String,
        /// Core-owned action copy; render verbatim.
        edit_text: String,
        save_text: String,
        cancel_text: String,
        /// Opaque transition action ids owned by the workflow engine.
        edit_action_id: String,
        save_action_id: String,
        cancel_action_id: String,
        /// When true, render as editable input. When false, render as static text with edit button.
        editing: bool,
        /// Most characters the input takes, prepared from the limit its
        /// save enforces.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_length: Option<usize>,
        validation_error: Option<String>,
        #[serde(default)]
        a11y: Option<A11y>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        info_key: Option<String>,
    },
    Divider,
    /// A picture drawn at its own proportions, never cropped to an avatar
    /// circle. `label` is spoken and stands in wherever pixels cannot.
    Image {
        id: String,
        image_data: Vec<u8>,
        label: String,
        size: Option<u16>,
    },
    /// Informational banner with an optional action button (e.g. preview mode indicator).
    Banner {
        text: String,
        action_label: String,
        action_id: String,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    /// An inline dropdown for selection UIs (e.g. theme, language).
    /// Reuses `UserAction::ListItemSelected` — no new action variant needed.
    Dropdown {
        id: String,
        label: String,
        selected: Option<String>,
        options: Vec<DropdownOption>,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    /// Circular avatar preview with optional brightness adjustment.
    ///
    /// Used in the Avatar Editor screen and as a display component.
    /// When `editable`, tapping forwards the core-supplied
    /// `edit_action_id` as `UserAction::ActionPressed` — the frontend
    /// never mints the id.
    ImageCircle {
        id: String,
        /// Raw image bytes (WebP/PNG/JPEG) to display, or None for
        /// initials-only fallback.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_data: Option<Vec<u8>>,
        /// Fallback initials text when no image is available.
        initials: String,
        /// Background color for initials fallback `[r, g, b]`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bg_color: Option<[u8; 3]>,
        /// Brightness adjustment (-0.3 to 0.3). 0.0 = no change.
        #[serde(default)]
        brightness: f32,
        /// Whether tapping opens the avatar editor (own card only).
        #[serde(default)]
        editable: bool,
        /// Action id the frontend forwards on tap when `editable`; core
        /// owns it (never minted frontend-side). `None` when not editable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edit_action_id: Option<String>,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    /// A range slider for continuous value input.
    ///
    /// Emits `UserAction::SliderChanged { component_id, value }` on
    /// value changes.
    Slider {
        id: String,
        label: String,
        /// Current value.
        value: f32,
        /// Minimum allowed value.
        min: f32,
        /// Maximum allowed value.
        max: f32,
        /// Step increment (0.0 = continuous).
        #[serde(default)]
        step: f32,
        /// Optional icon name for the min end (e.g., "sun.min").
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_icon: Option<String>,
        /// Optional icon name for the max end (e.g., "sun.max").
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_icon: Option<String>,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    /// Ongoing-status indicator carrying a terse label, a semantic
    /// kind (color category), and an optional tap action.
    ///
    /// Distinct semantic role from `Component::StatusIndicator`,
    /// which today renders screen-body status of in-progress
    /// operations (Sync / BackupRecovery / LinkResponder /
    /// RecoveryClaimReview / RecoveryHelp use sites). `Indicator`
    /// is the chrome-positioned counterpart — emitted by AppEngine
    /// overlays (offline / update / future sync-chrome) for app-level
    /// status that lives across screens, not as screen content.
    ///
    /// Per the shell-purity investigation
    /// (`_private/docs/investigations/2026-05-28-core-screen-composition-surface.md`):
    /// the variant is generic, not Sync-specific — same shape carries
    /// connectivity / backup-overdue / update-available / sync-state
    /// uses. Frontends render natively (iOS toolbar chip, GTK4 header
    /// status icon, Android Material chip) by typed dispatch, no
    /// action_id sniffing.
    Indicator {
        id: String,
        label: String,
        kind: IndicatorKind,
        /// Optional tap action. `None` = display-only (informational);
        /// `Some(id)` = tap fires `UserAction::ActionPressed { action_id: id }`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_id: Option<String>,
        #[serde(default)]
        a11y: Option<A11y>,
    },
    /// Sectioned action list — multiple labeled groups of tappable
    /// items, each rendered as a native section (SwiftUI `Section`,
    /// GTK4 ListBox group, Material category header). Distinct
    /// semantic role from flat `Component::ActionList`: ignoring
    /// the section grouping degrades UX from "structured menu" to
    /// "flat dump", so the discriminant belongs at variant level.
    ///
    /// Emits grouped settings entries
    /// (primary / secondary / data / legal) without forcing
    /// each frontend's renderer to special-case action_ids or
    /// reproduce a section table.
    SectionedActionList {
        id: String,
        sections: Vec<Section>,
    },
}

/// Semantic role hint for screen readers.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum AccessibilityRole {
    Button,
    Link,
    Heading,
    Image,
    Toggle,
    TextField,
    Alert,
}

/// Accessibility metadata for a UI component.
///
/// Populated by core engines so frontends can apply consistent a11y
/// attributes without inventing their own labels.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct A11y {
    /// Screen-reader label (maps to contentDescription/accessibilityLabel).
    pub label: Option<String>,
    /// Usage hint (maps to accessibilityHint/stateDescription).
    pub hint: Option<String>,
    /// Semantic role for screen readers.
    #[serde(default)]
    pub role: Option<AccessibilityRole>,
}

impl A11y {
    /// Label-only a11y — the common case where a component's visible
    /// text also serves as its screen-reader label, with no separate
    /// hint or role (M3 S5).
    pub fn labeled(label: String) -> Self {
        Self {
            label: Some(label),
            hint: None,
            role: None,
        }
    }
}

/// Text rendering style.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[non_exhaustive]
pub enum TextStyle {
    Title,
    Subtitle,
    Body,
    Caption,
}

/// Input field type hint for frontends.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[non_exhaustive]
pub enum InputType {
    Text,
    Phone,
    Email,
    Password,
    Number,
}

/// How field visibility is controlled in the UI.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[non_exhaustive]
pub enum VisibilityMode {
    /// No visibility column — display fields read-only.
    ReadOnly,
    /// Show/hide toggle per field.
    ShowHide,
    /// Per-group visibility controls.
    PerGroup,
}

/// A toggleable item in a list.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToggleItem {
    pub id: String,
    pub label: String,
    pub selected: bool,
    pub subtitle: Option<String>,
    #[serde(default)]
    pub a11y: Option<A11y>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_key: Option<String>,
}

/// An item in an info panel.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoItem {
    pub icon: Option<String>,
    pub title: String,
    pub detail: String,
}

/// An item in a settings group.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsItem {
    pub id: String,
    pub label: String,
    /// One-line description under the label. Serde-defaulted so
    /// pre-field payloads still decode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub kind: SettingsItemKind,
    #[serde(default)]
    pub a11y: Option<A11y>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_key: Option<String>,
}

/// The kind of a settings item.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum SettingsItemKind {
    Toggle { enabled: bool },
    Value { value: String },
    Link { detail: Option<String> },
    Destructive { label: String },
}

/// An item in an action list.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionListItem {
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    pub detail: Option<String>,
    #[serde(default)]
    pub a11y: Option<A11y>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_key: Option<String>,
}

/// Status for a status indicator component.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Status {
    Pending,
    InProgress,
    Success,
    Failed,
    Warning,
}

impl Status {
    /// Catalog key for the badge label. Construction sites resolve it
    /// (`status_label: t(status.label_key())`) so frontends render the
    /// label verbatim and never derive text from the discriminant.
    pub fn label_key(self) -> &'static str {
        match self {
            Status::Pending => "status.pending",
            Status::InProgress => "status.in_progress",
            Status::Success => "status.success",
            Status::Failed => "status.failed",
            Status::Warning => "status.warning",
        }
    }
}

/// Semantic kind for `Component::Indicator` — the four-state color
/// category each frontend maps to its theme palette.
///
/// Distinct from `Status` (used by `Component::StatusIndicator` for
/// in-progress screen-body operations). `IndicatorKind` is for
/// ongoing-state chrome and uses presentation-shaped categories
/// (semantic color roles), not domain-shaped lifecycle states.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum IndicatorKind {
    /// In-progress or freshly-confirmed — emphasis color (e.g. green / accent).
    Active,
    /// Failed / attention-required — error color (e.g. red / orange).
    Error,
    /// Idle / informational — muted color (e.g. gray / outline).
    Neutral,
    /// Transient busy state — animated indicator (e.g. spinner / pulse).
    Busy,
}

/// A named section within a `Component::SectionedActionList`.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub id: String,
    pub label: String,
    pub items: Vec<ActionListItem>,
}

/// QR code display mode.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum QrMode {
    Display,
    Scan,
}

/// Real-time scan quality indicator for QR camera viewfinder.
///
/// Frontends render this as a colored border/frame around the camera
/// preview to guide the user's device positioning:
/// - `Good` → green frame (QR reliably detected)
/// - `Weak` → yellow frame (QR detected but low confidence)
/// - `Poor` → orange frame (intermittent detection)
/// - `NoSignal` → red frame (nothing detected / wrong pointing)
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ScanQuality {
    Good,
    Weak,
    Poor,
    NoSignal,
}
