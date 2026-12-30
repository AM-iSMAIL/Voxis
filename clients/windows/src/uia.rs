//! UI Automation elements to the core's normalized accessibility nodes. Pure:
//! the real backend reads these fields with IUIAutomation (cached properties,
//! a cache request scoped to the target's top-level windows) and hands them
//! here, so the mapping and the privacy rules are tested on any OS.

use voxis_client_core::backend::AxAction;
use voxis_client_core::privacy::{self, AxNode, TargetBinding};
use voxis_client_core::protocol::{AxElement, AxFocus, AxResult};

/// UIA_*ControlTypeId values.
pub mod control {
    pub const BUTTON: i32 = 50000;
    pub const CHECK_BOX: i32 = 50002;
    pub const COMBO_BOX: i32 = 50003;
    pub const EDIT: i32 = 50004;
    pub const HYPERLINK: i32 = 50005;
    pub const IMAGE: i32 = 50006;
    pub const LIST_ITEM: i32 = 50007;
    pub const MENU: i32 = 50009;
    pub const MENU_ITEM: i32 = 50011;
    pub const RADIO_BUTTON: i32 = 50013;
    pub const SLIDER: i32 = 50015;
    pub const SPINNER: i32 = 50016;
    pub const TAB_ITEM: i32 = 50019;
    pub const TEXT: i32 = 50020;
    pub const TOOL_TIP: i32 = 50022;
    pub const TREE_ITEM: i32 = 50024;
    pub const CUSTOM: i32 = 50025;
    pub const GROUP: i32 = 50026;
    pub const DATA_ITEM: i32 = 50029;
    pub const DOCUMENT: i32 = 50030;
    pub const SPLIT_BUTTON: i32 = 50031;
    pub const WINDOW: i32 = 50032;
    pub const PANE: i32 = 50033;
}

pub fn is_terminal(control_type: i32, class_name: &str, automation_id: &str) -> bool {
    if !matches!(
        control_type,
        control::PANE | control::DOCUMENT | control::EDIT | control::CUSTOM
    ) {
        return false;
    }
    let class_lower = class_name.to_ascii_lowercase();
    class_name == "ConsoleWindowClass"
        || class_name == "CASCADIA_HOSTING_WINDOW_CLASS"
        || class_name == "TermControl"
        || class_lower == "mintty"
        || automation_id.eq_ignore_ascii_case("Text Area")
        || (control_type == control::PANE && class_lower.contains("terminal"))
}

pub fn role(control_type: i32) -> &'static str {
    use control::*;
    match control_type {
        BUTTON | SPLIT_BUTTON => "button",
        EDIT => "field",
        DOCUMENT => "document", // a whole page or document: not a text field for the focus floor
        HYPERLINK => "link",
        TAB_ITEM => "tab",
        MENU_ITEM => "menuitem",
        DATA_ITEM => "cell",
        LIST_ITEM | TREE_ITEM => "row",
        CHECK_BOX => "checkbox",
        RADIO_BUTTON => "radio",
        COMBO_BOX => "combobox",
        SLIDER | SPINNER => "slider",
        TEXT => "text",
        IMAGE => "image",
        WINDOW => "window",
        _ => "group",
    }
}

pub fn role_for(control_type: i32, class_name: &str, automation_id: &str) -> &'static str {
    role_for_with_aria(control_type, class_name, automation_id, "")
}

pub fn aria_role(control_type: i32, aria_properties: &str) -> Option<&'static str> {
    if !matches!(control_type, control::GROUP | control::CUSTOM | control::PANE) {
        return None;
    }
    let val = parse_aria_property(aria_properties, "role")?;
    for token in val.split_whitespace() {
        let mapped = match token.trim_matches('"').to_ascii_lowercase().as_str() {
            "button" => Some("button"),
            "link" => Some("link"),
            "tab" => Some("tab"),
            "menuitem" | "menuitemcheckbox" | "menuitemradio" => Some("menuitem"),
            "checkbox" | "switch" => Some("checkbox"),
            "textbox" | "searchbox" => Some("field"),
            "radio" => Some("radio"),
            "combobox" => Some("combobox"),
            "slider" => Some("slider"),
            _ => None,
        };
        if mapped.is_some() {
            return mapped;
        }
    }
    None
}

pub fn role_for_with_aria(
    control_type: i32,
    class_name: &str,
    automation_id: &str,
    aria_properties: &str,
) -> &'static str {
    if is_terminal(control_type, class_name, automation_id) {
        "terminal"
    } else {
        aria_role(control_type, aria_properties).unwrap_or_else(|| role(control_type))
    }
}

/// UIA_*PropertyId values the backend's one cache request holds. The value
/// (ValuePattern.Value) is deliberately not cached: it is read afterwards for
/// text fields only, and never for a password field or anything under it.
pub mod property {
    pub const BOUNDING_RECTANGLE: i32 = 30001;
    pub const PROCESS_ID: i32 = 30002;
    pub const CONTROL_TYPE: i32 = 30003;
    pub const NAME: i32 = 30005;
    pub const IS_ENABLED: i32 = 30010;
    pub const AUTOMATION_ID: i32 = 30011;
    pub const HELP_TEXT: i32 = 30013;
    pub const IS_PASSWORD: i32 = 30019;
    pub const CLASS_NAME: i32 = 30012;
    /// UIA_IsOffscreenPropertyId.
    pub const IS_OFFSCREEN: i32 = 30022;
    /// WindowPattern.IsModal.
    pub const WINDOW_IS_MODAL: i32 = 30077;
    /// UIA_IsTogglePatternAvailablePropertyId (cached bool, zero extra RPCs).
    pub const IS_TOGGLE_AVAILABLE: i32 = 30041;
    /// UIA_ToggleToggleStatePropertyId (0=Off, 1=On, 2=Indeterminate).
    pub const TOGGLE_STATE: i32 = 30086;
    /// UIA_AriaPropertiesPropertyId (placeholder, role, etc. in browsers/WinUI).
    pub const ARIA_PROPERTIES: i32 = 30102;
    /// UIA_FullDescriptionPropertyId (accessible description / tooltip fallback).
    pub const FULL_DESCRIPTION: i32 = 30159;
    /// Windows 10 1809 and later; added to the cache request when the
    /// system knows it (an older one refuses the id).
    pub const IS_DIALOG: i32 = 30174;

    pub const CACHED: [i32; 8] = [
        BOUNDING_RECTANGLE,
        PROCESS_ID,
        CONTROL_TYPE,
        NAME,
        IS_ENABLED,
        AUTOMATION_ID,
        HELP_TEXT,
        IS_PASSWORD,
    ];

    /// Cached too, each only when the system accepts it: they tell a dialog
    /// (`uia::is_dialog`), and an unknown one reads as "not a dialog".
    pub const DIALOG: [i32; 3] = [CLASS_NAME, WINDOW_IS_MODAL, IS_DIALOG];

    /// Extra metadata cached opportunistically if supported by the OS.
    pub const EXTRA: [i32; 5] = [
        ARIA_PROPERTIES,
        FULL_DESCRIPTION,
        IS_OFFSCREEN,
        IS_TOGGLE_AVAILABLE,
        TOGGLE_STATE,
    ];
}

/// Extract a single key from a UIA `AriaProperties` string (e.g. `"placeholder=Search;role=dialog"`).
pub fn parse_aria_property(aria: &str, wanted_key: &str) -> Option<String> {
    if aria.is_empty() {
        return None;
    }
    for entry in aria.split(';') {
        let Some((k, v)) = entry.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(wanted_key) {
            let val = v.trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// The window class of a classic Win32 dialog box (MessageBox, the common
/// dialogs, DialogBox).
pub const DIALOG_CLASS: &str = "#32770";

/// A dialog or alert: UIA's IsDialog (set by apps and browsers for
/// role="dialog" and role="alertdialog"), a modal window (WindowPattern
/// IsModal), or a classic Win32 dialog box window. Its name and text are the
/// `dialog` of every element in it.
pub fn is_dialog(e: &UiaElement) -> bool {
    let aria_dialog = parse_aria_property(&e.aria_properties, "role")
        .is_some_and(|r| r.eq_ignore_ascii_case("dialog") || r.eq_ignore_ascii_case("alertdialog"));
    e.is_dialog || e.is_modal || aria_dialog || (e.control_type == control::WINDOW && e.class_name == DIALOG_CLASS)
}

/// Layer classification for transient/overlay UIA containers.
pub fn element_layer(e: &UiaElement) -> Option<&'static str> {
    let aria_role = parse_aria_property(&e.aria_properties, "role");
    if e.control_type == control::MENU
        || aria_role
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case("menu") || r.eq_ignore_ascii_case("menubar"))
        || e.class_name == "#32768"
    {
        return Some("menu");
    }
    if e.control_type == control::TOOL_TIP
        || e.class_name.contains("Popup")
        || e.class_name.contains("Flyout")
        || aria_role.as_deref().is_some_and(|r| r.eq_ignore_ascii_case("tooltip"))
    {
        return Some("popover");
    }
    if is_dialog(e) {
        return Some("dialog");
    }
    if e.control_type == control::WINDOW {
        return Some("window");
    }
    None
}

/// Longest field value put in an element table.
pub const MAX_VALUE_CHARS: usize = 200;
/// Longest element name/help/ancestor text.
pub const MAX_NAME_CHARS: usize = 120;

/// Is the value of this element read for the table? Text fields and combo
/// boxes only, never a password field, never anything under one.
pub fn reads_value(control_type: i32, is_password: bool, under_password: bool) -> bool {
    !is_password && !under_password && matches!(control_type, control::EDIT | control::COMBO_BOX)
}

/// A field value as the table holds it: at most MAX_VALUE_CHARS characters.
pub fn clip_value(v: &str) -> String {
    v.chars().take(MAX_VALUE_CHARS).collect()
}

fn clip_name(v: &str) -> String {
    v.trim().chars().take(MAX_NAME_CHARS).collect()
}

/// The control patterns an element supports, asked at act time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Patterns {
    pub invoke: bool,
    pub toggle: bool,
    pub selection_item: bool,
    pub expand_collapse: bool,
    pub value: bool,
    pub text: bool,
    /// LegacyIAccessiblePattern: classic Win32 controls that offer none of
    /// the patterns above still have a default action (from public #75).
    pub default_action: bool,
}

/// The UIA properties the backend caches for each element.
#[derive(Debug, Clone, Default)]
pub struct UiaElement {
    /// Index of the live IUIAutomationElement in the backend's store.
    pub handle: usize,
    pub patterns: Patterns,
    pub control_type: i32,
    pub name: String,
    pub automation_id: String,
    pub help_text: String,
    pub full_description: String,
    pub aria_properties: String,
    /// ValuePattern.Value; never read for password fields.
    pub value: Option<String>,
    pub is_enabled: bool,
    /// UIA_IsPasswordPropertyId.
    pub is_password: bool,
    pub process_id: u32,
    /// BoundingRectangle mapped to frame pixels by the backend.
    pub rect: [i64; 4],
    /// UIA_ClassNamePropertyId.
    pub class_name: String,
    /// UIA_IsDialogPropertyId.
    pub is_dialog: bool,
    /// UIA_WindowIsModalPropertyId.
    pub is_modal: bool,
    pub children: Vec<UiaElement>,
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn placeholder_of(e: &UiaElement) -> Option<String> {
    if e.is_password {
        return None;
    }
    parse_aria_property(&e.aria_properties, "placeholder").map(|s| clip_name(&s))
}

fn help_of(e: &UiaElement) -> Option<String> {
    if e.is_password {
        return None;
    }
    non_empty(&e.help_text)
        .or_else(|| non_empty(&e.full_description))
        .map(|s| clip_name(&s))
}

/// `start_time` answers the start time of a pid (GetProcessTimes), so each
/// node carries the app instance it belongs to and the core can drop nodes
/// of any other process.
pub fn to_ax(e: &UiaElement, start_time: &dyn Fn(u32) -> Option<u64>) -> AxNode {
    let base_role = role_for_with_aria(e.control_type, &e.class_name, &e.automation_id, &e.aria_properties);
    let role = if e.patterns.toggle && matches!(base_role, "group" | "pane") {
        "checkbox"
    } else {
        base_role
    };
    let value = if e.is_password {
        None
    } else if e.value.is_some() {
        e.value.clone()
    } else if role == "checkbox" {
        parse_aria_property(&e.aria_properties, "checked")
            .or_else(|| parse_aria_property(&e.aria_properties, "pressed"))
            .and_then(|v| match v.to_ascii_lowercase().as_str() {
                "true" => Some("on".into()),
                "false" => Some("off".into()),
                "mixed" => Some("mixed".into()),
                _ => None,
            })
    } else {
        None
    };
    AxNode {
        role: role.to_string(),
        title: non_empty(&e.name),
        label: non_empty(&e.help_text),
        placeholder: placeholder_of(e),
        id: non_empty(&e.automation_id),
        value,
        enabled: e.is_enabled,
        secure: e.is_password,
        owner: start_time(e.process_id).map(|start_time| TargetBinding {
            pid: e.process_id,
            start_time,
        }),
        rect: e.rect,
        dialog: !e.is_password && is_dialog(e),
        children: if e.is_password {
            Vec::new()
        } else {
            e.children.iter().map(|c| to_ax(c, start_time)).collect()
        },
    }
}

/// Build an enriched `AxElement` table directly from `UiaElement` trees,
/// populating `help`, `placeholder`, `ancestor`, `dialog`, and `layer`.
/// Matches `privacy::element_table`'s ordering, filtering, and 150-element cap.
pub fn to_ax_elements_with_context(
    roots: &[UiaElement],
    binding: TargetBinding,
    frame: [u32; 2],
    start_time: &dyn Fn(u32) -> Option<u64>,
) -> (Vec<AxElement>, bool) {
    let ax_roots: Vec<AxNode> = roots.iter().map(|r| to_ax(r, start_time)).collect();
    let (mut table, truncated) = privacy::element_table(&ax_roots, binding, frame);

    // Collect (help, placeholder, ancestor, layer) for every matching element in
    // the exact same visibility walk so we enrich without changing core's ordering.
    #[derive(Clone)]
    struct Meta {
        role: String,
        title: Option<String>,
        id: Option<String>,
        rect: [i64; 4],
        help: Option<String>,
        placeholder: Option<String>,
        ancestor: Option<String>,
        layer: Option<String>,
    }

    fn collect_meta(
        e: &UiaElement,
        binding: TargetBinding,
        start_time: &dyn Fn(u32) -> Option<u64>,
        inherited_ancestor: Option<&str>,
        inherited_layer: Option<&str>,
        out: &mut Vec<Meta>,
    ) {
        if e.is_password || start_time(e.process_id) != Some(binding.start_time) || e.process_id != binding.pid {
            return;
        }
        let r = role_for_with_aria(e.control_type, &e.class_name, &e.automation_id, &e.aria_properties);
        let own_name = non_empty(&e.name).or_else(|| non_empty(&e.help_text));
        let next_layer = element_layer(e).or(inherited_layer);
        // Propagate inherited ancestor (windows never pass their title down).
        let next_ancestor = if e.control_type == control::WINDOW {
            None
        } else {
            own_name
                .as_deref()
                .map(clip_name)
                .filter(|s| !s.is_empty())
                .or_else(|| inherited_ancestor.map(str::to_string))
        };
        let layer_for_el = next_layer.filter(|&l| l != "window").map(str::to_string);
        out.push(Meta {
            role: r.to_string(),
            title: non_empty(&e.name),
            id: non_empty(&e.automation_id),
            rect: e.rect,
            help: help_of(e),
            placeholder: placeholder_of(e),
            ancestor: inherited_ancestor.map(str::to_string),
            layer: layer_for_el,
        });
        for c in &e.children {
            collect_meta(c, binding, start_time, next_ancestor.as_deref(), next_layer, out);
        }
    }

    let mut metas = Vec::new();
    for root in roots {
        collect_meta(root, binding, start_time, None, None, &mut metas);
    }

    for el in &mut table {
        if let Some(m) = metas
            .iter()
            .find(|m| m.role == el.role && m.title == el.title && m.id == el.id && m.rect == [el.x, el.y, el.w, el.h])
        {
            el.help = m.help.clone();
            if el.placeholder.is_none() {
                el.placeholder = m.placeholder.clone();
            }
            el.ancestor = m.ancestor.clone();
            el.layer = m.layer.clone();
        }
    }
    (table, truncated)
}

/// Build a full `AxResult` with enriched elements and target `windows` rects.
#[allow(clippy::too_many_arguments)]
pub fn to_ax_result(
    query_id: String,
    app: Option<String>,
    roots: &[UiaElement],
    binding: TargetBinding,
    region: [f64; 4],
    frame: [u32; 2],
    target_windows: &[[f64; 4]],
    start_time: &dyn Fn(u32) -> Option<u64>,
) -> AxResult {
    let (elements, _) = to_ax_elements_with_context(roots, binding, frame, start_time);
    let sx = frame[0] as f64 / region[2].max(1.0);
    let sy = frame[1] as f64 / region[3].max(1.0);
    let windows: Vec<[i64; 4]> = target_windows
        .iter()
        .filter(|w| w[2] > 0.0 && w[3] > 0.0)
        .map(|w| {
            [
                ((w[0] - region[0]) * sx).round() as i64,
                ((w[1] - region[1]) * sy).round() as i64,
                (w[2] * sx).round() as i64,
                (w[3] * sy).round() as i64,
            ]
        })
        .collect();
    AxResult {
        query_id,
        app,
        elements,
        windows: (!windows.is_empty()).then_some(windows),
        frame: Some(frame),
    }
}

/// Safely construct `AxFocus` for `client.state.ax_focus`. Never exposes any
/// password value; for password fields, drops context too.
pub fn to_ax_focus(
    control_type: i32,
    class_name: &str,
    automation_id: &str,
    name: &str,
    help_text: &str,
    is_password: bool,
    context: Option<&str>,
) -> Option<AxFocus> {
    let r = if is_password {
        "field"
    } else {
        role_for(control_type, class_name, automation_id)
    };
    let title = if is_password {
        non_empty(name).map(|s| clip_name(&s)).unwrap_or_default()
    } else {
        non_empty(name)
            .or_else(|| non_empty(help_text))
            .map(|s| clip_name(&s))
            .unwrap_or_default()
    };
    let ctx = if is_password {
        None
    } else {
        context.and_then(non_empty).map(|s| clip_name(&s))
    };
    Some(AxFocus {
        role: r.to_string(),
        title,
        context: ctx,
        after_cmd: None,
    })
}

/// Outcome of probing the currently focused UIA element for password redaction.
#[derive(Debug, Clone, PartialEq)]
pub enum SecureFocusCheck {
    None,
    Secure { rect: [f64; 4] },
    NoBounds,
    AccessDenied,
    Unknown(String),
}

/// Decision for a frame: mask these screen-space rects, or fail-closed hold.
#[derive(Debug, Clone, PartialEq)]
pub enum SecureVerdict {
    Mask(Vec<[f64; 4]>),
    Hold(String),
}

pub fn valid_screen_rect(r: [f64; 4]) -> bool {
    r.iter().all(|v| v.is_finite()) && r[2] > 0.0 && r[3] > 0.0
}

/// Fail-closed evaluation for `SecureFieldMask`:
/// - `AccessDenied` (elevated focused window / `E_ACCESSDENIED`) -> Hold
/// - `NoBounds` (focused password field without finite positive bounds) -> Hold
/// - `Unknown` -> Hold
/// - `Secure { rect }` with invalid bounds -> Hold (`no_bounds`)
/// - Otherwise -> Mask all valid detected password rects.
pub fn evaluate_secure_mask(focus: SecureFocusCheck, scanned_rects: Vec<[f64; 4]>) -> SecureVerdict {
    let mut mask_rects: Vec<[f64; 4]> = scanned_rects.into_iter().filter(|r| valid_screen_rect(*r)).collect();
    match focus {
        SecureFocusCheck::AccessDenied => {
            SecureVerdict::Hold("frame held: focused window is elevated or inaccessible (E_ACCESSDENIED)".into())
        }
        SecureFocusCheck::NoBounds => {
            SecureVerdict::Hold("frame held: focused password field has no bounds (no_bounds)".into())
        }
        SecureFocusCheck::Unknown(why) => {
            SecureVerdict::Hold(format!("frame held: focused element could not be checked ({why})"))
        }
        SecureFocusCheck::Secure { rect } => {
            if !valid_screen_rect(rect) {
                return SecureVerdict::Hold("frame held: focused password field has no bounds (no_bounds)".into());
            }
            mask_rects.push(rect);
            SecureVerdict::Mask(mask_rects)
        }
        SecureFocusCheck::None => SecureVerdict::Mask(mask_rects),
    }
}

/// Whether a screen-space rect `[x, y, w, h]` has positive area and intersects `region` `[x, y, w, h]`.
pub fn rects_intersect(rect: [i64; 4], region: [f64; 4]) -> bool {
    if rect[2] <= 0 || rect[3] <= 0 || region[2] <= 0.0 || region[3] <= 0.0 {
        return false;
    }
    let rx1 = rect[0] as f64;
    let ry1 = rect[1] as f64;
    let rx2 = rx1 + rect[2] as f64;
    let ry2 = ry1 + rect[3] as f64;
    rx2 > region[0] && rx1 < region[0] + region[2] && ry2 > region[1] && ry1 < region[1] + region[3]
}

/// Whether a non-root UIA node (and its subtree) should be pruned before
/// allocating a live handle or walking children: offscreen elements, zero-area
/// elements, and non-window nodes completely outside the captured region.
pub fn should_prune(
    depth: usize,
    control_type: i32,
    is_offscreen: bool,
    rect: [i64; 4],
    has_rect: bool,
    region: [f64; 4],
) -> bool {
    if depth == 0 || control_type == control::WINDOW {
        return false;
    }
    if is_offscreen {
        return true;
    }
    has_rect && (rect[2] <= 0 || rect[3] <= 0 || !rects_intersect(rect, region))
}

/// A BoundingRectangle (`[left, top, width, height]` in screen pixels) to
/// pixels of the frame that shows `region` (global points; on Windows the
/// client is per-monitor DPI aware, so points are physical pixels) at `frame`.
pub fn frame_rect(screen: [f64; 4], region: [f64; 4], frame: [u32; 2]) -> [i64; 4] {
    let sx = frame[0] as f64 / region[2];
    let sy = frame[1] as f64 / region[3];
    [
        ((screen[0] - region[0]) * sx).round() as i64,
        ((screen[1] - region[1]) * sy).round() as i64,
        (screen[2] * sx).round() as i64,
        (screen[3] * sy).round() as i64,
    ]
}

/// The live element the session picked from the table: walked with the same
/// rules as the table (other processes and password subtrees skipped), same
/// role and names, rect within a pixel. None when it is gone.
pub fn locate<'a>(
    roots: &'a [UiaElement],
    el: &AxElement,
    start_time: &dyn Fn(u32) -> Option<u64>,
    target: TargetBinding,
) -> Option<&'a UiaElement> {
    fn walk<'a>(
        e: &'a UiaElement,
        el: &AxElement,
        start_time: &dyn Fn(u32) -> Option<u64>,
        target: TargetBinding,
    ) -> Option<&'a UiaElement> {
        if e.is_password || start_time(e.process_id) != Some(target.start_time) || e.process_id != target.pid {
            return None;
        }
        let n = to_ax(
            &UiaElement {
                children: Vec::new(),
                ..e.clone()
            },
            start_time,
        );
        let close = |a: i64, b: i64| (a - b).abs() <= 1;
        if n.role == el.role
            && (
                n.title.as_ref(),
                n.label.as_ref(),
                n.placeholder.as_ref(),
                n.id.as_ref(),
            ) == (
                el.title.as_ref(),
                el.label.as_ref(),
                el.placeholder.as_ref(),
                el.id.as_ref(),
            )
            && close(n.rect[0], el.x)
            && close(n.rect[1], el.y)
            && close(n.rect[2], el.w)
            && close(n.rect[3], el.h)
        {
            return Some(e);
        }
        e.children.iter().find_map(|c| walk(c, el, start_time, target))
    }
    roots.iter().find_map(|r| walk(r, el, start_time, target))
}

/// What the backend does through UI Automation for one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiaAct {
    Invoke,
    Toggle,
    Select,
    Expand,
    /// LegacyIAccessiblePattern.DoDefaultAction: the last press fallback.
    DefaultAction,
    Focus,
    /// ValuePattern.SetValue with the whole new value.
    SetValue(String),
    /// Focus the control via AX and type text via tagged input (TextPattern / fallback).
    FocusAndInsert(String),
}

impl UiaAct {
    /// `observed.via` for the result.
    pub fn via(&self) -> &'static str {
        match self {
            UiaAct::Invoke | UiaAct::Toggle | UiaAct::Select | UiaAct::Expand | UiaAct::DefaultAction => "ax-press",
            UiaAct::Focus => "ax-focus",
            UiaAct::SetValue(_) => "ax-value",
            UiaAct::FocusAndInsert(_) => "ax-insert",
        }
    }
}

/// Pick the pattern for an action, without the pointer. `current` is the
/// field's ValuePattern.Value read just before (never for a password field);
/// typed text is appended to it. `background` is the session mode: in
/// Background mode the client must not steal foreground focus (#747), so
/// actions whose whole point is focusing are refused with a recoverable
/// `background_focus` error the planner can work around (invoke by
/// coordinate, or switch modes). Invoke/SetValue still run: refusing
/// them would break background element work entirely, and whether the
/// target window incidentally activates is the app's doing, reported
/// honestly in the issue thread for the maintainer's call.
pub fn plan_act(e: &UiaElement, action: &AxAction, current: Option<&str>, background: bool) -> Result<UiaAct, String> {
    if e.is_password {
        return Err("bad_command: secure text fields are never read or typed by element".into());
    }
    let p = e.patterns;
    let role_name = role_for_with_aria(e.control_type, &e.class_name, &e.automation_id, &e.aria_properties);
    if background {
        let wants_focus = match action {
            AxAction::Focus => true,
            // Press on a field plans to Focus (below): same refusal.
            AxAction::Press => matches!(role_name, "field" | "combobox" | "document"),
            AxAction::Insert(_) => !p.value && p.text,
        };
        if wants_focus {
            return Err(
                "background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode"
                    .into(),
            );
        }
    }
    let field = matches!(role_name, "field" | "combobox" | "document");
    let toggle_first = p.toggle
        && (matches!(role_name, "checkbox" | "switch") || matches!(e.control_type, control::CUSTOM | control::GROUP));
    Ok(match action {
        AxAction::Focus => UiaAct::Focus,
        AxAction::Press if toggle_first => UiaAct::Toggle,
        AxAction::Press if p.invoke => UiaAct::Invoke,
        AxAction::Press if p.toggle => UiaAct::Toggle,
        AxAction::Press if p.selection_item => UiaAct::Select,
        AxAction::Press if p.expand_collapse => UiaAct::Expand,
        // "press #N" on a text field focuses it (the planner prompt says so).
        AxAction::Press if field => UiaAct::Focus,
        // Only when no modern pattern is there: one action, chosen here, never a try-and-fall-through.
        AxAction::Press if p.default_action => UiaAct::DefaultAction,
        AxAction::Press => return Err("bad_command: element has no press action".into()),
        AxAction::Insert(text) if p.value => {
            if let Some(current) = current {
                UiaAct::SetValue(format!("{current}{text}"))
            } else if p.text && !background {
                UiaAct::FocusAndInsert(text.clone())
            } else {
                return Err("bad_command: could not read the current field value".into());
            }
        }
        AxAction::Insert(text) if p.text => UiaAct::FocusAndInsert(text.clone()),
        AxAction::Insert(_) => return Err("bad_command: element takes no text".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxis_client_core::privacy::element_table;

    #[test]
    fn a_document_is_not_a_text_field() {
        // The brain treats "field" as a text field that keeps focus; a
        // Document is a whole web page or document.
        assert_eq!(role(control::DOCUMENT), "document");
        assert_eq!(role(control::EDIT), "field");
    }

    #[test]
    fn maps_controls_and_never_lists_password_fields_or_other_processes() {
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let el = |control_type, name: &str, pid, rect| UiaElement {
            control_type,
            name: name.into(),
            is_enabled: true,
            process_id: pid,
            rect,
            ..Default::default()
        };
        let mut pw = el(control::EDIT, "Password", 10, [0, 40, 100, 20]);
        pw.is_password = true;
        pw.value = Some("hunter2".into());
        let mut window = el(control::WINDOW, "Sign in", 10, [0, 0, 400, 300]);
        window.children = vec![
            el(control::EDIT, "User", 10, [0, 10, 100, 20]),
            pw,
            el(control::BUTTON, "OK", 10, [0, 80, 50, 20]),
            el(control::BUTTON, "Injected", 11, [0, 120, 50, 20]),
        ];
        let start = |pid: u32| Some(if pid == 10 { 99 } else { 1 });
        let node = to_ax(&window, &start);
        assert_eq!(node.children[1].value, None);
        let (table, _) = element_table(&[node], me, [400, 300]);
        let names: Vec<_> = table
            .iter()
            .map(|e| (e.role.as_str(), e.title.clone().unwrap()))
            .collect();
        assert_eq!(names, vec![("field", "User".to_string()), ("button", "OK".to_string())]);
        assert_eq!(role(control::SPLIT_BUTTON), "button");
        assert_eq!(role(12345), "group");
    }

    #[test]
    fn a_button_in_a_dialog_carries_its_text() {
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let start = |pid: u32| (pid == 10).then_some(99);
        let el = |control_type, name: &str, rect| UiaElement {
            control_type,
            name: name.into(),
            is_enabled: true,
            process_id: 10,
            rect,
            ..Default::default()
        };
        type Mark = fn(&mut UiaElement);
        let dialogs: [(&str, Mark); 4] = [
            ("IsDialog", |d| d.is_dialog = true),
            ("modal window", |d| d.is_modal = true),
            ("Win32 dialog box", |d| d.class_name = DIALOG_CLASS.into()),
            ("pane with IsDialog (a web dialog)", |d| {
                d.control_type = 50033; // Pane
                d.is_dialog = true;
            }),
        ];
        for (what, mark) in dialogs {
            let mut d = el(control::WINDOW, "Delete report?", [50, 50, 300, 200]);
            mark(&mut d);
            d.children = vec![
                el(control::TEXT, "This cannot be undone.", [60, 60, 200, 20]),
                el(control::BUTTON, "OK", [60, 150, 50, 20]),
            ];
            let mut main = el(control::WINDOW, "Reports", [0, 0, 400, 300]);
            main.children = vec![el(control::BUTTON, "New", [10, 10, 50, 20]), d];
            let (table, _) = element_table(&[to_ax(&main, &start)], me, [400, 300]);
            let dialog = |t: &str| {
                table
                    .iter()
                    .find(|e| e.title.as_deref() == Some(t))
                    .unwrap()
                    .dialog
                    .clone()
            };
            assert_eq!(
                dialog("OK").as_deref(),
                Some("Delete report? This cannot be undone."),
                "{what}"
            );
            assert_eq!(dialog("New"), None, "{what}: outside the dialog");
        }
        // An ordinary window, and a pane that only has the dialog class name, are not dialogs.
        let mut pane = el(50033, "x", [0, 0, 1, 1]);
        pane.class_name = DIALOG_CLASS.into();
        assert!(!is_dialog(&el(control::WINDOW, "Reports", [0, 0, 1, 1])) && !is_dialog(&pane));
    }

    #[test]
    fn rects_map_into_the_frame() {
        // A 2560-wide region shown in a 1280-wide frame, offset by its origin.
        assert_eq!(
            frame_rect([300.0, 200.0, 100.0, 40.0], [100.0, 100.0, 2560.0, 1600.0], [1280, 800]),
            [100, 50, 50, 20]
        );
        assert_eq!(
            frame_rect([0.0, 0.0, 10.0, 10.0], [0.0, 0.0, 100.0, 100.0], [100, 100]),
            [0, 0, 10, 10]
        );
    }

    fn fixture() -> (UiaElement, TargetBinding) {
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let mut field = UiaElement {
            handle: 1,
            control_type: control::EDIT,
            name: "Name".into(),
            is_enabled: true,
            process_id: 10,
            rect: [10, 20, 200, 24],
            ..Default::default()
        };
        field.patterns.value = true;
        let mut button = UiaElement {
            handle: 2,
            control_type: control::BUTTON,
            name: "Press me".into(),
            is_enabled: true,
            process_id: 10,
            rect: [10, 100, 90, 30],
            ..Default::default()
        };
        button.patterns.invoke = true;
        let mut pw = UiaElement {
            handle: 3,
            control_type: control::EDIT,
            name: "Press me".into(),
            is_password: true,
            is_enabled: true,
            process_id: 10,
            rect: [10, 100, 90, 30],
            ..Default::default()
        };
        pw.patterns = Patterns {
            invoke: true,
            value: true,
            ..Default::default()
        };
        let window = UiaElement {
            handle: 0,
            control_type: control::WINDOW,
            name: "Fixture".into(),
            is_enabled: true,
            process_id: 10,
            rect: [0, 0, 400, 300],
            children: vec![pw, field, button],
            ..Default::default()
        };
        (window, me)
    }

    #[test]
    fn locate_finds_the_table_element_and_never_a_password_field() {
        let (window, me) = fixture();
        let start = |pid: u32| (pid == 10).then_some(99);
        let (table, _) = element_table(&[to_ax(&window, &start)], me, [400, 300]);
        let button = table.iter().find(|e| e.role == "button").unwrap();
        // The password field has the same name and rect; it is skipped, the button found.
        assert_eq!(
            locate(std::slice::from_ref(&window), button, &start, me)
                .unwrap()
                .handle,
            2
        );
        let mut moved = button.clone();
        moved.y += 5;
        assert!(locate(std::slice::from_ref(&window), &moved, &start, me).is_none());
        let reused = TargetBinding { pid: 10, start_time: 1 };
        assert!(
            locate(std::slice::from_ref(&window), button, &start, reused).is_none(),
            "pid reused"
        );
    }

    #[test]
    fn actions_pick_a_pattern_without_the_pointer() {
        let (window, _) = fixture();
        let [pw, field, button] = [&window.children[0], &window.children[1], &window.children[2]];
        assert_eq!(plan_act(button, &AxAction::Press, None, false).unwrap(), UiaAct::Invoke);
        assert_eq!(
            plan_act(button, &AxAction::Focus, None, false).unwrap().via(),
            "ax-focus"
        );
        assert!(plan_act(button, &AxAction::Insert("x".into()), None, false).is_err());
        assert_eq!(plan_act(field, &AxAction::Press, None, false).unwrap(), UiaAct::Focus);
        let insert = AxAction::Insert("lo".into());
        let set = plan_act(field, &insert, Some("hel"), false).unwrap();
        assert_eq!((set.via(), set), ("ax-value", UiaAct::SetValue("hello".into())));
        let empty = plan_act(field, &insert, Some(""), false).unwrap();
        assert_eq!(empty, UiaAct::SetValue("lo".into()));
        assert!(plan_act(field, &insert, None, false).is_err());
        assert!(plan_act(pw, &AxAction::Insert("secret".into()), None, false).is_err());
        assert!(plan_act(pw, &AxAction::Press, None, false).is_err());
        let mut check = UiaElement {
            control_type: control::CHECK_BOX,
            ..Default::default()
        };
        check.patterns.toggle = true;
        check.patterns.invoke = true;
        assert_eq!(plan_act(&check, &AxAction::Press, None, false).unwrap(), UiaAct::Toggle);
        let custom_switch = UiaElement {
            control_type: control::CUSTOM,
            name: "Bluetooth".into(),
            aria_properties: "checked=true".into(),
            patterns: Patterns {
                toggle: true,
                invoke: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            plan_act(&custom_switch, &AxAction::Press, None, false).unwrap(),
            UiaAct::Toggle
        );
        let node = to_ax(&custom_switch, &|_| Some(1));
        assert_eq!(node.role, "checkbox");
        assert_eq!(node.value.as_deref(), Some("on"));
        let text = UiaElement {
            control_type: control::TEXT,
            ..Default::default()
        };
        assert!(plan_act(&text, &AxAction::Press, None, false).is_err());
    }

    #[test]
    fn default_action_is_the_last_press_fallback_and_never_for_passwords() {
        // A classic Win32 control with only LegacyIAccessible: pressable without the pointer.
        let mut legacy = UiaElement {
            control_type: control::BUTTON,
            ..Default::default()
        };
        legacy.patterns.default_action = true;
        let act = plan_act(&legacy, &AxAction::Press, None, false).unwrap();
        assert_eq!((act.via(), act), ("ax-press", UiaAct::DefaultAction));
        // A modern pattern always wins; a text field is still focused, not "pressed".
        legacy.patterns.invoke = true;
        assert_eq!(
            plan_act(&legacy, &AxAction::Press, None, false).unwrap(),
            UiaAct::Invoke
        );
        let mut field = UiaElement {
            control_type: control::EDIT,
            ..Default::default()
        };
        field.patterns.default_action = true;
        assert_eq!(plan_act(&field, &AxAction::Press, None, false).unwrap(), UiaAct::Focus);
        // Never on a password field, and never for typing.
        let mut pw = UiaElement {
            control_type: control::EDIT,
            is_password: true,
            ..Default::default()
        };
        pw.patterns.default_action = true;
        assert!(plan_act(&pw, &AxAction::Press, None, false).is_err());
        let mut other = UiaElement {
            control_type: control::BUTTON,
            ..Default::default()
        };
        other.patterns.default_action = true;
        assert!(plan_act(&other, &AxAction::Insert("x".into()), None, false).is_err());
    }

    #[test]
    fn values_are_read_for_plain_fields_only() {
        assert!(reads_value(control::EDIT, false, false));
        assert!(!reads_value(control::EDIT, true, false), "password field");
        assert!(!reads_value(control::EDIT, false, true), "under a password field");
        assert!(!reads_value(control::BUTTON, false, false));
        assert!(!reads_value(control::DOCUMENT, false, false), "documents can be huge");
        assert_eq!(clip_value(&"x".repeat(500)).len(), MAX_VALUE_CHARS);
        assert!(
            !property::CACHED.contains(&30045) && !property::DIALOG.contains(&30045),
            "the value is never in the cache request"
        );
    }
    #[test]
    fn background_refuses_focus_stealing_actions() {
        // #747: in Background mode, Focus and Press-on-a-field (which plans
        // to Focus) would steal the foreground window. Refuse recoverably.
        let button = UiaElement {
            control_type: control::BUTTON,
            patterns: Patterns {
                invoke: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let field = UiaElement {
            control_type: control::EDIT,
            patterns: Patterns {
                value: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let err = plan_act(&button, &AxAction::Focus, None, true).unwrap_err();
        assert!(err.starts_with("background_focus"), "{err}");
        let err = plan_act(&field, &AxAction::Press, None, true).unwrap_err();
        assert!(err.starts_with("background_focus"), "{err}");
        // Invoke and SetValue still run in Background.
        assert_eq!(plan_act(&button, &AxAction::Press, None, true).unwrap(), UiaAct::Invoke);
        assert!(matches!(
            plan_act(&field, &AxAction::Insert("x".into()), Some(""), true).unwrap(),
            UiaAct::SetValue(_)
        ));
        // Drive mode (background=false) keeps Focus.
        assert_eq!(plan_act(&button, &AxAction::Focus, None, false).unwrap(), UiaAct::Focus);
    }

    #[test]
    fn terminal_role_and_context_fields_map_cleanly() {
        assert_eq!(role_for(control::PANE, "ConsoleWindowClass", ""), "terminal");
        assert_eq!(role_for(control::DOCUMENT, "TermControl", "Text Area"), "terminal");
        assert_eq!(role_for(control::PANE, "SomeCustomPane", ""), "group");
        assert_eq!(
            parse_aria_property("role=dialog;placeholder=Search files", "placeholder").as_deref(),
            Some("Search files")
        );

        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let start = |pid: u32| (pid == 10).then_some(99);
        let mut menu = UiaElement {
            control_type: control::MENU,
            name: "File Menu".into(),
            is_enabled: true,
            process_id: 10,
            rect: [0, 0, 200, 120],
            ..Default::default()
        };
        menu.children.push(UiaElement {
            control_type: control::MENU_ITEM,
            name: "Open".into(),
            help_text: "Open a file".into(),
            is_enabled: true,
            process_id: 10,
            rect: [5, 10, 180, 24],
            ..Default::default()
        });
        let mut search = UiaElement {
            control_type: control::EDIT,
            aria_properties: "placeholder=Search...".into(),
            full_description: "Type query".into(),
            is_enabled: true,
            process_id: 10,
            rect: [10, 150, 200, 24],
            ..Default::default()
        };
        search.patterns.text = true;
        let win = UiaElement {
            control_type: control::WINDOW,
            name: "MainWindow".into(),
            is_enabled: true,
            process_id: 10,
            rect: [0, 0, 400, 300],
            children: vec![menu, search],
            ..Default::default()
        };
        let res = to_ax_result(
            "q1".into(),
            Some("App".into()),
            std::slice::from_ref(&win),
            me,
            [0.0, 0.0, 400.0, 300.0],
            [400, 300],
            &[[0.0, 0.0, 400.0, 300.0]],
            &start,
        );
        assert_eq!(res.windows, Some(vec![[0, 0, 400, 300]]));
        let open = res
            .elements
            .iter()
            .find(|e| e.title.as_deref() == Some("Open"))
            .unwrap();
        assert_eq!(open.layer.as_deref(), Some("menu"));
        assert_eq!(open.ancestor.as_deref(), Some("File Menu"));
        assert_eq!(open.help.as_deref(), Some("Open a file"));
        let field = res.elements.iter().find(|e| e.role == "field").unwrap();
        assert_eq!(field.placeholder.as_deref(), Some("Search..."));
        assert_eq!(field.ancestor, None, "window titles never become ancestor context");
        assert_eq!(
            plan_act(&win.children[1], &AxAction::Insert("hi".into()), None, false).unwrap(),
            UiaAct::FocusAndInsert("hi".into())
        );
        assert!(plan_act(&win.children[1], &AxAction::Insert("hi".into()), None, true).is_err());
    }

    #[test]
    fn focus_and_secure_mask_fail_closed() {
        let f_pw = to_ax_focus(control::EDIT, "Edit", "pw", "Password", "", true, Some("Sign in")).unwrap();
        assert_eq!(f_pw.role, "field");
        assert_eq!(f_pw.context, None);
        assert_eq!(
            evaluate_secure_mask(SecureFocusCheck::AccessDenied, vec![[0.0, 0.0, 10.0, 10.0]]),
            SecureVerdict::Hold("frame held: focused window is elevated or inaccessible (E_ACCESSDENIED)".into())
        );
        assert_eq!(
            evaluate_secure_mask(SecureFocusCheck::NoBounds, vec![]),
            SecureVerdict::Hold("frame held: focused password field has no bounds (no_bounds)".into())
        );
        assert_eq!(
            evaluate_secure_mask(
                SecureFocusCheck::Secure {
                    rect: [10.0, 20.0, 0.0, 20.0]
                },
                vec![]
            ),
            SecureVerdict::Hold("frame held: focused password field has no bounds (no_bounds)".into())
        );
        assert_eq!(
            evaluate_secure_mask(
                SecureFocusCheck::Secure {
                    rect: [10.0, 20.0, 100.0, 24.0]
                },
                vec![[1.0, 2.0, 30.0, 10.0]]
            ),
            SecureVerdict::Mask(vec![[1.0, 2.0, 30.0, 10.0], [10.0, 20.0, 100.0, 24.0]])
        );
    }

    #[test]
    fn aria_roles_map_interactive_web_containers_and_keep_cards_in_table() {
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let start = |pid: u32| (pid == 10).then_some(99);
        let mk = |control_type, name: &str, aria: &str, y| UiaElement {
            control_type,
            name: name.into(),
            aria_properties: aria.into(),
            is_enabled: true,
            process_id: 10,
            rect: [10, y, 200, 40],
            ..Default::default()
        };
        let win = UiaElement {
            control_type: control::WINDOW,
            name: "YouTube - Brave".into(),
            is_enabled: true,
            process_id: 10,
            rect: [0, 0, 800, 600],
            children: vec![
                mk(control::GROUP, "Play video", "role=button;haspopup=false", 10),
                mk(control::CUSTOM, "Rust Video Card", "role=link", 60),
                mk(control::PANE, "Shorts", "role=tab;selected=false", 110),
                mk(control::GROUP, "Add to queue", "role=menuitem", 160),
                mk(control::CUSTOM, "Autoplay", "role=checkbox;checked=true", 210),
                mk(control::GROUP, "Search box", "placeholder=Search;role=textbox", 260),
                mk(control::GROUP, "Ignored wrapper", "role=presentation", 310),
                mk(control::IMAGE, "Thumb", "role=button", 360),
            ],
            ..Default::default()
        };
        let (table, _) = element_table(&[to_ax(&win, &start)], me, [800, 600]);
        let roles: Vec<_> = table
            .iter()
            .map(|e| (e.role.as_str(), e.title.as_deref().unwrap_or("")))
            .collect();
        assert_eq!(
            roles,
            vec![
                ("button", "Play video"),
                ("link", "Rust Video Card"),
                ("tab", "Shorts"),
                ("menuitem", "Add to queue"),
                ("checkbox", "Autoplay"),
                ("field", "Search box"),
                ("image", "Thumb"),
            ]
        );
        // ARIA textbox on GROUP/CUSTOM/PANE is also treated as "field" by plan_act.
        let search_el = &win.children[5];
        assert!(
            plan_act(search_el, &AxAction::Press, None, true)
                .unwrap_err()
                .starts_with("background_focus")
        );
        assert_eq!(
            plan_act(search_el, &AxAction::Press, None, false).unwrap(),
            UiaAct::Focus
        );
    }

    #[test]
    fn should_prune_skips_offscreen_zero_area_and_disjoint_non_root_nodes() {
        let region = [0.0, 0.0, 1280.0, 720.0];
        // Depth 0 root and child WINDOWs are never pruned.
        assert!(!should_prune(0, control::WINDOW, true, [0, 0, 0, 0], true, region));
        assert!(!should_prune(
            1,
            control::WINDOW,
            true,
            [2000, 2000, 100, 100],
            true,
            region
        ));
        // Offscreen, zero-area, or completely off-region non-root elements are pruned.
        assert!(should_prune(1, control::GROUP, true, [10, 10, 100, 50], true, region));
        assert!(should_prune(1, control::PANE, false, [10, 10, 0, 50], true, region));
        assert!(should_prune(1, control::CUSTOM, false, [10, 10, 50, -1], true, region));
        assert!(should_prune(
            1,
            control::GROUP,
            false,
            [10, 800, 200, 100],
            true,
            region
        ));
        // Visible or partially intersecting elements are kept; missing rect (!has_rect) isn't eagerly pruned.
        assert!(!should_prune(
            1,
            control::GROUP,
            false,
            [1200, 700, 200, 100],
            true,
            region
        ));
        assert!(!should_prune(1, control::PANE, false, [0, 0, 0, 0], false, region));
    }
}
