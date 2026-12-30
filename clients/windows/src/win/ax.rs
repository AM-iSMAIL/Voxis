//! UI Automation on the bound target only: ElementFromHandleBuildCache on each
//! of the target's top-level windows with one cache request (control view,
//! subtree), then `uia::to_ax`. Field values are read afterwards for plain
//! text fields only; a password field, and anything under one, is never read.
//!
//! A Store app is read from its CoreWindow (winlist::owner), never from the
//! frame host that draws every Store app.
//!
//! Acting never touches the pointer: InvokePattern, TogglePattern,
//! SelectionItemPattern, ExpandCollapsePattern, ValuePattern.SetValue and
//! SetFocus on the element the session picked from the table, and as the last
//! press choice LegacyIAccessible DoDefaultAction (classic Win32 controls with
//! none of those patterns). One action is chosen in `uia::plan_act`; never a
//! password field.

use std::time::Duration;

use voxis_client_core::backend::{Accessibility, AxAction};
use voxis_client_core::plan::PlannedEvent;
use voxis_client_core::privacy::{AxNode, TargetBinding};
use voxis_client_core::protocol::{AxElement, AxFocus, Mode};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern, IUIAutomationSelectionItemPattern,
    IUIAutomationTextPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern, TreeScope_Subtree,
    UIA_AriaPropertiesPropertyId, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ClassNamePropertyId,
    UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId, UIA_FullDescriptionPropertyId, UIA_HelpTextPropertyId,
    UIA_InvokePatternId, UIA_IsDialogPropertyId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId, UIA_IsTogglePatternAvailablePropertyId, UIA_LegacyIAccessiblePatternId,
    UIA_NamePropertyId, UIA_PROPERTY_ID, UIA_ProcessIdPropertyId, UIA_SelectionItemPatternId, UIA_TextPatternId,
    UIA_TogglePatternId, UIA_ToggleToggleStatePropertyId, UIA_ValuePatternId, UIA_WindowIsModalPropertyId,
};
use windows::core::BSTR;

use super::{input, probe};
use crate::uia::{self, Patterns, UiaAct, UiaElement, property};
use crate::winlist;

// The pure module's ids are the SDK's: checked when this compiles for Windows.
const _: () = {
    assert!(UIA_BoundingRectanglePropertyId.0 == property::BOUNDING_RECTANGLE);
    assert!(UIA_ProcessIdPropertyId.0 == property::PROCESS_ID);
    assert!(UIA_ControlTypePropertyId.0 == property::CONTROL_TYPE);
    assert!(UIA_NamePropertyId.0 == property::NAME);
    assert!(UIA_IsEnabledPropertyId.0 == property::IS_ENABLED);
    assert!(UIA_AutomationIdPropertyId.0 == property::AUTOMATION_ID);
    assert!(UIA_HelpTextPropertyId.0 == property::HELP_TEXT);
    assert!(UIA_IsPasswordPropertyId.0 == property::IS_PASSWORD);
    assert!(UIA_ClassNamePropertyId.0 == property::CLASS_NAME);
    assert!(UIA_WindowIsModalPropertyId.0 == property::WINDOW_IS_MODAL);
    assert!(UIA_AriaPropertiesPropertyId.0 == property::ARIA_PROPERTIES);
    assert!(UIA_FullDescriptionPropertyId.0 == property::FULL_DESCRIPTION);
    assert!(UIA_IsDialogPropertyId.0 == property::IS_DIALOG);
    assert!(UIA_IsOffscreenPropertyId.0 == property::IS_OFFSCREEN);
    assert!(UIA_IsTogglePatternAvailablePropertyId.0 == property::IS_TOGGLE_AVAILABLE);
    assert!(UIA_ToggleToggleStatePropertyId.0 == property::TOGGLE_STATE);
};

/// Bounds of one read, so a huge app cannot stall the session.
const MAX_NODES: usize = 3000;
const MAX_VISITED: usize = 12_000;
const MAX_DEPTH: usize = 40;

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("uia: {what}: {e}")
}

/// A cached boolean property; false when it is not cached, not supported or
/// not a boolean.
unsafe fn cached_bool(e: &IUIAutomationElement, id: i32) -> bool {
    // SAFETY: a cached read on an element from this thread's UIA client.
    unsafe { e.GetCachedPropertyValue(UIA_PROPERTY_ID(id)) }
        .ok()
        .and_then(|v| bool::try_from(&v).ok())
        .unwrap_or(false)
}

/// A cached i32 property; None when not cached, not supported or not an integer.
unsafe fn cached_i32(e: &IUIAutomationElement, id: i32) -> Option<i32> {
    // SAFETY: a cached read on an element from this thread's UIA client.
    unsafe { e.GetCachedPropertyValue(UIA_PROPERTY_ID(id)) }
        .ok()
        .and_then(|v| i32::try_from(&v).ok())
}

/// A cached string property; empty when not cached, not supported or not a BSTR.
unsafe fn cached_string(e: &IUIAutomationElement, id: i32) -> String {
    // SAFETY: a cached read on an element from this thread's UIA client.
    unsafe { e.GetCachedPropertyValue(UIA_PROPERTY_ID(id)) }
        .ok()
        .and_then(|v| BSTR::try_from(&v).ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

pub struct WinAx {
    /// Background mode (#747): focus-stealing UIA actions are refused.
    background: bool,
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    /// Live elements of the last read, indexed by `UiaElement::handle`.
    store: Vec<IUIAutomationElement>,
    last: Vec<UiaElement>,
}

impl WinAx {
    pub fn new(background: bool) -> Result<WinAx, String> {
        // SAFETY: COM is initialized (MTA) by win::init.
        unsafe {
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(err("CUIAutomation"))?;
            let cache = uia.CreateCacheRequest().map_err(err("cache request"))?;
            for id in property::CACHED {
                cache.AddProperty(UIA_PROPERTY_ID(id)).map_err(err("cache property"))?;
            }
            for id in property::DIALOG {
                // An older system refuses IsDialog: the others still tell a dialog.
                let _ = cache.AddProperty(UIA_PROPERTY_ID(id));
            }
            for id in property::EXTRA {
                let _ = cache.AddProperty(UIA_PROPERTY_ID(id));
            }
            cache.SetTreeScope(TreeScope_Subtree).map_err(err("tree scope"))?;
            cache
                .SetTreeFilter(&uia.ControlViewCondition().map_err(err("control view"))?)
                .map_err(err("tree filter"))?;
            Ok(WinAx {
                background,
                uia,
                cache,
                store: Vec::new(),
                last: Vec::new(),
            })
        }
    }

    /// Cached roots from the most recent [`Accessibility::tree`] call, for
    /// building enriched [`voxis_client_core::protocol::AxResult`] tables.
    pub fn last_roots(&self) -> &[UiaElement] {
        &self.last
    }

    /// One cached element to the pure struct; its value read only when allowed.
    fn read(
        &mut self,
        e: &IUIAutomationElement,
        under_password: bool,
        depth: usize,
        region: [f64; 4],
        visited: &mut usize,
    ) -> Result<Option<UiaElement>, String> {
        if self.store.len() >= MAX_NODES || *visited >= MAX_VISITED {
            return Ok(None);
        }
        *visited += 1;
        // SAFETY: cached reads on an element from this thread's UIA client.
        unsafe {
            let control_type = e.CachedControlType().map(|c| c.0).unwrap_or(0); // unknown: "group", never listed as a control
            let is_password = e.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(true); // unknown: treat as secret
            let rect_res = e.CachedBoundingRectangle();
            let has_rect = rect_res.is_ok();
            let r = rect_res.unwrap_or_default();
            let rect = [
                r.left as i64,
                r.top as i64,
                (r.right - r.left) as i64,
                (r.bottom - r.top) as i64,
            ];
            let process_id = e.CachedProcessId().unwrap_or(0) as u32;
            // Never store, read value from, or recurse under password fields.
            if is_password || under_password {
                return Ok(Some(UiaElement {
                    handle: usize::MAX,
                    control_type,
                    name: e.CachedName().map(|s| s.to_string()).unwrap_or_default(),
                    automation_id: e.CachedAutomationId().map(|s| s.to_string()).unwrap_or_default(),
                    is_enabled: e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(false),
                    is_password: true,
                    process_id,
                    rect,
                    class_name: e.CachedClassName().map(|s| s.to_string()).unwrap_or_default(),
                    ..Default::default()
                }));
            }
            let is_offscreen = e.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
            if uia::should_prune(depth, control_type, is_offscreen, rect, has_rect, region) {
                return Ok(None);
            }
            let keep_handle = depth == 0 || has_rect;
            let handle = if keep_handle {
                let h = self.store.len();
                self.store.push(e.clone());
                h
            } else {
                usize::MAX
            };
            let mut out = UiaElement {
                handle,
                control_type,
                name: e.CachedName().map(|s| s.to_string()).unwrap_or_default(),
                automation_id: e.CachedAutomationId().map(|s| s.to_string()).unwrap_or_default(),
                help_text: e.CachedHelpText().map(|s| s.to_string()).unwrap_or_default(),
                full_description: cached_string(e, property::FULL_DESCRIPTION),
                aria_properties: cached_string(e, property::ARIA_PROPERTIES),
                is_enabled: e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(false),
                is_password: false,
                process_id,
                class_name: e.CachedClassName().map(|s| s.to_string()).unwrap_or_default(),
                is_dialog: cached_bool(e, property::IS_DIALOG),
                is_modal: cached_bool(e, property::WINDOW_IS_MODAL),
                // Screen rect for now; mapped to frame pixels by `tree`.
                rect,
                ..Default::default()
            };
            if keep_handle
                && uia::reads_value(control_type, false, false)
                && let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                && let Ok(v) = p.CurrentValue()
            {
                out.value = Some(uia::clip_value(&v.to_string()));
            }
            // Pure cached reads: zero extra cross-process COM RPCs per node.
            if cached_bool(e, property::IS_TOGGLE_AVAILABLE) {
                out.patterns.toggle = true;
                if out.value.is_none() {
                    out.value = match cached_i32(e, property::TOGGLE_STATE) {
                        Some(1) => Some("on".into()),
                        Some(0) => Some("off".into()),
                        Some(2) => Some("mixed".into()),
                        _ => None,
                    };
                }
            }
            if depth < MAX_DEPTH
                && self.store.len() < MAX_NODES
                && *visited < MAX_VISITED
                && let Ok(children) = e.GetCachedChildren()
            {
                let n = children.Length().unwrap_or(0);
                for i in 0..n {
                    if self.store.len() >= MAX_NODES || *visited >= MAX_VISITED {
                        break;
                    }
                    if let Ok(c) = children.GetElement(i)
                        && let Some(child) = self.read(&c, false, depth + 1, region, visited)?
                    {
                        out.children.push(child);
                    }
                }
            }
            if !keep_handle && out.children.is_empty() {
                return Ok(None);
            }
            Ok(Some(out))
        }
    }

    fn patterns(e: &IUIAutomationElement) -> Patterns {
        // SAFETY: pattern queries on a live element; failures mean "not supported".
        unsafe {
            Patterns {
                invoke: e
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .is_ok(),
                toggle: e
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .is_ok(),
                selection_item: e
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                    .is_ok(),
                expand_collapse: e
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .is_ok(),
                value: e
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .is_ok(),
                text: e
                    .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                    .is_ok(),
                default_action: e
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.CurrentDefaultAction())
                    .is_ok_and(|a| !a.is_empty()),
            }
        }
    }

    fn focus_context(&self, el: &IUIAutomationElement, pid: u32) -> Option<String> {
        // SAFETY: read-only ControlViewWalker parent lookup on live UIA elements.
        unsafe {
            let walker = self.uia.ControlViewWalker().ok()?;
            let mut cur = el.clone();
            for _ in 0..4 {
                let Ok(parent) = walker.GetParentElement(&cur) else {
                    break;
                };
                if parent.CurrentProcessId().ok().map(|p| p as u32) != Some(pid) {
                    break;
                }
                if parent.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(true) {
                    return None;
                }
                let name = parent.CurrentName().map(|s| s.to_string()).unwrap_or_default();
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
                cur = parent;
            }
            None
        }
    }
}

fn map_rects(e: &mut UiaElement, region: [f64; 4], frame: [u32; 2]) {
    let r = e.rect;
    e.rect = uia::frame_rect([r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64], region, frame);
    for c in &mut e.children {
        map_rects(c, region, frame);
    }
}

impl Accessibility for WinAx {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.store.clear();
        self.last.clear();
        if probe::start_time(target.pid) != Some(target.start_time) {
            return Err("uia: the target app exited".into());
        }
        // Only the target's own top-level windows: no other process is read.
        // File Explorer's desktop and taskbars are left out (winlist::ax_windows).
        let windows = probe::windows();
        let classes: Vec<(isize, String)> = winlist::paint_order(&windows, target)
            .into_iter()
            .rev()
            .map(|(hwnd, _)| (hwnd, probe::class_name(probe::hwnd(hwnd))))
            .collect();
        let classes: Vec<(isize, &str)> = classes.iter().map(|(h, c)| (*h, c.as_str())).collect();
        let mut visited = 0;
        for hwnd in winlist::ax_windows(&classes) {
            // A Store app is read from its CoreWindow: the frame around it
            // belongs to the frame host, and to_ax drops other processes' nodes.
            let (pid, root) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid {
                continue; // changed owner between the list and the read
            }
            // SAFETY: a window of the target, checked just above.
            let root = match unsafe { self.uia.ElementFromHandleBuildCache(probe::hwnd(root), &self.cache) } {
                Ok(r) => r,
                Err(_) => continue, // closed between the list and the read
            };
            if let Some(mut e) = self.read(&root, false, 0, region, &mut visited)? {
                map_rects(&mut e, region, frame);
                self.last.push(e);
            }
        }
        let start = probe::memo_start_time();
        Ok(self.last.iter().map(|e| uia::to_ax(e, &start)).collect())
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        let start = probe::memo_start_time();
        let found = uia::locate(&self.last, element, &start, target)
            .ok_or("stale_target")?
            .clone();
        let live = self.store.get(found.handle).ok_or("stale_target")?.clone();
        // Verify the live element still belongs to the bound process instance.
        let live_pid = unsafe { live.CurrentProcessId() }.map(|p| p as u32).unwrap_or(0);
        if live_pid != target.pid || probe::start_time(target.pid) != Some(target.start_time) {
            return Err("off_target_element".into());
        }
        let mut e = found;
        e.patterns = Self::patterns(&live);
        // The current text, to append to (never read for a password field:
        // plan_act refuses those before anything is read or written).
        let current = if matches!(action, AxAction::Insert(_)) && !e.is_password {
            // SAFETY: ValuePattern on a live, non-password element of the target.
            unsafe {
                let p = live
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .ok();
                if let Some(p) = &p
                    && p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true)
                {
                    return Err("bad_command: the field is read-only".into());
                }
                p.and_then(|p| p.CurrentValue().ok()).map(|v| v.to_string())
            }
        } else {
            None
        };
        let act = uia::plan_act(&e, action, current.as_deref(), self.background)?;
        match &act {
            // SAFETY: pattern calls on a live element of the bound target.
            UiaAct::Invoke => unsafe {
                live.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .and_then(|p| p.Invoke())
            }
            .map_err(err("act"))?,
            UiaAct::Toggle => unsafe {
                live.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .and_then(|p| p.Toggle())
            }
            .map_err(err("act"))?,
            UiaAct::Select => unsafe {
                live.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                    .and_then(|p| p.Select())
            }
            .map_err(err("act"))?,
            UiaAct::Expand => unsafe {
                live.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .and_then(|p| p.Expand())
            }
            .map_err(err("act"))?,
            UiaAct::DefaultAction => unsafe {
                live.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.DoDefaultAction())
            }
            .map_err(err("act"))?,
            UiaAct::Focus => unsafe { live.SetFocus() }.map_err(err("act"))?,
            UiaAct::SetValue(v) => unsafe {
                live.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .and_then(|p| p.SetValue(&BSTR::from(v.as_str())))
            }
            .map_err(err("act"))?,
            UiaAct::FocusAndInsert(text) => {
                // SAFETY: SetFocus on a live non-password element of the bound target.
                unsafe { live.SetFocus() }.map_err(err("focus"))?;
                std::thread::sleep(Duration::from_millis(25));
                use voxis_client_core::backend::Input;
                let mut inp = input::WinInput::default();
                inp.post(
                    &[PlannedEvent::Unicode { text: text.clone() }],
                    Mode::Drive,
                    Some(target),
                )?;
            }
        }
        Ok(act.via())
    }

    fn act_with_options(
        &mut self,
        target: TargetBinding,
        element: &AxElement,
        action: &AxAction,
        ax_only: bool,
    ) -> Result<&'static str, String> {
        let res = self.act(target, element, action);
        if ax_only {
            res.map_err(|e| {
                if e == "stale_target"
                    || e == "element_disabled"
                    || e == "no_target_app"
                    || e == "off_target_element"
                    || e == "background_focus"
                    || e.starts_with("background_focus:")
                    || e.starts_with("ax_focus_failed")
                {
                    e
                } else {
                    format!("ax_focus_failed: {e}")
                }
            })
        } else {
            res
        }
    }

    fn focused_element(&mut self, target: Option<TargetBinding>) -> Option<AxFocus> {
        // SAFETY: read-only UIA queries on the current focused element.
        unsafe {
            let el = self.uia.GetFocusedElement().ok()?;
            let pid = el.CurrentProcessId().ok()? as u32;
            if let Some(binding) = target
                && (pid != binding.pid || probe::start_time(pid) != Some(binding.start_time))
            {
                return None;
            }
            // Fail closed: treat an unreadable IsPassword as secret.
            let is_password = el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(true);
            let control_type = el.CurrentControlType().map(|c| c.0).unwrap_or(0);
            let class_name = el.CurrentClassName().map(|s| s.to_string()).unwrap_or_default();
            let automation_id = el.CurrentAutomationId().map(|s| s.to_string()).unwrap_or_default();
            let name = el.CurrentName().map(|s| s.to_string()).unwrap_or_default();
            let help_text = el.CurrentHelpText().map(|s| s.to_string()).unwrap_or_default();
            let context = if is_password {
                None
            } else {
                self.focus_context(&el, pid)
            };
            uia::to_ax_focus(
                control_type,
                &class_name,
                &automation_id,
                &name,
                &help_text,
                is_password,
                context.as_deref(),
            )
        }
    }
}
