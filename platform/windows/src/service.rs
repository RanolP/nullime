//! The TSF text service: activation, key routing to the engine, focus changes.
//!
//! Threading: TSF calls every method on the app's UI thread (apartment model),
//! so state sits in RefCells. Each borrow is released before calling back into
//! TSF, because a synchronous edit session re-enters this object.

use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use windows::core::{implement, IUnknownImpl, Interface, Ref, BOOL, GUID};
use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow};
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, IEnumTfDisplayAttributeInfo, ITfCategoryMgr, ITfComposition, ITfCompositionSink, ITfCompositionSink_Impl, ITfContext,
    ITfDisplayAttributeInfo, ITfDisplayAttributeProvider, ITfDisplayAttributeProvider_Impl, ITfDocumentMgr, ITfKeyEventSink,
    ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfSource, ITfTextInputProcessorEx, ITfTextInputProcessorEx_Impl,
    ITfTextInputProcessor_Impl, ITfThreadMgr, ITfThreadMgrEventSink, ITfThreadMgrEventSink_Impl, GUID_PROP_ATTRIBUTE,
};

use nullime_types::{Key, KeyEvent, Response, Segment};

use crate::engine::EngineHandle;

use crate::candidate_window::CandidateWindow;
use crate::composition;
use crate::display_attribute::{self, GUID_ATTR_FOCUSED, GUID_ATTR_INPUT};
use crate::keymap::map_key;
use crate::log;
use crate::trace;

/// Compartment values a host app's IMM32 bridge (CUAS) reads: thread
/// OPENCLOSE / INPUTMODE_CONVERSION, context KEYBOARD_DISABLED / EMPTYCONTEXT.
fn compartments(tm: Option<&ITfThreadMgr>, ctx: Option<&ITfContext>) -> Value {
    use windows::Win32::UI::TextServices::{
        ITfCompartmentMgr, GUID_COMPARTMENT_EMPTYCONTEXT, GUID_COMPARTMENT_KEYBOARD_DISABLED, GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
        GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
    };
    fn read(mgr: Option<ITfCompartmentMgr>, g: &GUID) -> Value {
        let Some(mgr) = mgr else { return Value::Null };
        match unsafe { mgr.GetCompartment(g).and_then(|c| c.GetValue()) } {
            Ok(v) => i32::try_from(&v).map(Value::from).unwrap_or(Value::Null),
            Err(e) => json!({ "err": trace::hr(e.code()) }),
        }
    }
    let thread = tm.and_then(|t| t.cast::<ITfCompartmentMgr>().ok());
    let context = ctx.and_then(|c| c.cast::<ITfCompartmentMgr>().ok());
    json!({
        "open": read(thread.clone(), &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE),
        "conversion": read(thread, &GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION),
        "disabled": read(context.clone(), &GUID_COMPARTMENT_KEYBOARD_DISABLED),
        "empty": read(context, &GUID_COMPARTMENT_EMPTYCONTEXT),
    })
}

/// The context says no text input: KEYBOARD_DISABLED or EMPTYCONTEXT is nonzero.
fn ime_off(ctx: &ITfContext) -> bool {
    use windows::Win32::UI::TextServices::{ITfCompartmentMgr, GUID_COMPARTMENT_EMPTYCONTEXT, GUID_COMPARTMENT_KEYBOARD_DISABLED};
    let Ok(mgr) = ctx.cast::<ITfCompartmentMgr>() else { return false };
    [GUID_COMPARTMENT_KEYBOARD_DISABLED, GUID_COMPARTMENT_EMPTYCONTEXT]
        .iter()
        .any(|g| unsafe { mgr.GetCompartment(g).and_then(|c| c.GetValue()) }.ok().and_then(|v| i32::try_from(&v).ok()).is_some_and(|v| v != 0))
}

fn class_name(hwnd:windows::Win32::Foundation::HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// Window handle and class of the context's active view, plus the foreground
/// window; the class name is how a host toolkit (Qt, SDL, ...) is recognised.
fn window_info(ctx: Option<&ITfContext>) -> Value {
    let view = ctx.and_then(|c| unsafe { c.GetActiveView() }.ok());
    let wnd = view.and_then(|v| unsafe { v.GetWnd() }.ok());
    let fg = unsafe { GetForegroundWindow() };
    json!({
        "view_hwnd": wnd.map(|h| format!("{:#x}", h.0 as usize)),
        "view_class": wnd.map(class_name),
        "foreground_hwnd": format!("{:#x}", fg.0 as usize),
        "foreground_class": class_name(fg),
    })
}

/// vk plus the WM_KEYDOWN lparam fields and live modifier state.
fn key_info(wparam: WPARAM, lparam: LPARAM) -> Value {
    let l = lparam.0 as u32;
    let down = |vk: u16| unsafe { GetKeyState(vk as i32) } < 0;
    json!({
        "vk": format!("{:#x}", wparam.0),
        "lparam": format!("{l:#010x}"),
        "scan": (l >> 16) & 0xff,
        "repeat": l & 0xffff,
        "extended": l & (1 << 24) != 0,
        "prev_down": l & (1 << 30) != 0,
        "released": l & (1 << 31) != 0,
        "shift": down(VK_SHIFT.0),
        "ctrl": down(VK_CONTROL.0),
        "alt": down(VK_MENU.0),
        "caps": unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 != 0,
    })
}

#[derive(Clone, Copy, Default)]
pub struct Atoms {
    pub input: u32,
    pub focused: u32,
}

#[derive(Default)]
struct Session {
    thread_mgr: Option<ITfThreadMgr>,
    client_id: u32,
    thread_mgr_cookie: Option<u32>,
    key_sink_advised: bool,
    atoms: Atoms,
    candidates: Option<CandidateWindow>,
    composition: Option<ITfComposition>,
    /// The context the open composition lives in; focus changes commit into it.
    composition_context: Option<ITfContext>,
}

#[implement(ITfTextInputProcessorEx, ITfKeyEventSink, ITfThreadMgrEventSink, ITfCompositionSink, ITfDisplayAttributeProvider)]
pub struct TextService {
    engine: RefCell<EngineHandle>,
    session: RefCell<Session>,
    /// Mirrors `Response.preedit.is_some()` of the last engine reply, so
    /// OnTestKeyDown can predict the engine without mutating it.
    composing: Cell<bool>,
    /// The text the previous key put in the document, when that key went to
    /// the app and the engine saw it (`feed_idle`). The engine's context is
    /// then at least as new as the app's; a document read that does not end
    /// in it is stale (macOS showed `:ㅂ` from such a read) and is skipped.
    /// Enter is stored as `'\n'` and also matches `'\r'`.
    fed: Cell<Option<char>>,
    /// engine_new already written to the trace file.
    announced: Cell<bool>,
}

impl TextService {
    pub fn new() -> TextService {
        crate::server::lock();
        TextService {
            engine: RefCell::new(EngineHandle::new()),
            session: RefCell::default(),
            composing: Cell::new(false),
            fed: Cell::new(None),
            announced: Cell::new(false),
        }
    }

    pub fn atoms(&self) -> Atoms {
        self.session.borrow().atoms
    }

    pub fn composition(&self) -> Option<ITfComposition> {
        self.session.borrow().composition.clone()
    }

    pub fn set_composition(&self, composition: Option<ITfComposition>, context: Option<ITfContext>) {
        let mut s = self.session.borrow_mut();
        s.composition = composition;
        s.composition_context = context;
    }

    pub fn show_candidates(&self, segment: &Segment, anchor: RECT) {
        match &self.session.borrow().candidates {
            Some(w) => w.show(segment, anchor),
            None => trace::emit("candidates_show", || json!({ "skipped": "no candidate window" })),
        }
    }

    pub fn hide_candidates(&self) {
        if let Some(w) = &self.session.borrow().candidates {
            w.hide();
        }
    }

    /// Id of this service's engine in trace events (engine_* events carry it).
    fn engine_id(&self) -> usize {
        &self.engine as *const _ as usize
    }

    fn engine_key(&self, ev: KeyEvent) -> Response {
        // Idle is the one moment a rebuilt engine can take over: no preedit to lose.
        if !self.composing.get() {
            trace::engine_refresh(self.engine_id(), &mut self.engine.borrow_mut());
        }
        trace::engine_key(self.engine_id(), &mut self.engine.borrow_mut(), ev)
    }

    fn engine_reset(&self, why: &str) -> Response {
        trace::engine_reset(self.engine_id(), &mut self.engine.borrow_mut(), why)
    }

    /// Whether the engine will want this key, and the branch that decided it.
    /// Space/Enter/Other/Hanja while composing say yes so OnKeyDown gets to commit
    /// first; OnKeyDown then reports the engine's real `handled`, which hands
    /// those keys on to the app (D5).
    fn decide(&self, ev: Option<&KeyEvent>, context: Option<&ITfContext>) -> (bool, &'static str) {
        let Some(ev) = ev else { return (false, "bare_modifier_or_unmapped") };
        if self.composing.get() {
            (true, "composing")
        } else if context.is_some_and(ime_off) {
            // Browsers mark non-editable focus (Gmail's j/k shortcuts) and
            // password fields this way; the app must see the plain key.
            (false, "idle_ime_off")
        } else if ev.key == Key::Hanja {
            // Nothing to convert; the app may bind the key itself (D27).
            (false, "idle_hanja")
        } else if !matches!(ev.key, Key::Char(_)) {
            (false, "idle_non_char")
        } else if ev.modifier {
            (false, "idle_char_with_modifier")
        } else if !matches!(ev.key, Key::Char(c) if c.is_ascii_alphabetic()) {
            // Digits and symbols with nothing buffered go straight to the app.
            (false, "idle_non_letter_char")
        } else {
            (true, "idle_plain_char")
        }
    }
}

impl Drop for TextService {
    fn drop(&mut self) {
        crate::server::unlock();
    }
}

fn current_key(wparam: WPARAM, lparam: LPARAM) -> Option<KeyEvent> {
    let down = |vk: u16| unsafe { GetKeyState(vk as i32) } < 0;
    map_key(wparam.0 as u16, ((lparam.0 as u32 >> 16) & 0xff) as u8, down(VK_SHIFT.0), down(VK_CONTROL.0), down(VK_MENU.0))
}

impl TextService_Impl {
    fn apply(&self, context: &ITfContext, response: Response, sync: bool) {
        self.composing.set(response.preedit.is_some());
        let client_id = self.session.borrow().client_id;
        let sink: ITfCompositionSink = self.to_interface();
        composition::request(self.to_object(), sink, client_id, context, response, sync);
    }

    /// A key the app gets while idle still tells the engine what now sits
    /// before the cursor: `:` attaches the next word (vim `:q`), Space and
    /// Enter detach it. Apps that expose no text (terminals, IMM32 apps
    /// behind CUAS) depend on this. Feeding twice (OnTestKeyDown, then
    /// OnKeyDown) leaves the same context.
    fn feed_idle(&self, ev: Option<&KeyEvent>) {
        let Some(ev) = ev.filter(|ev| !self.composing.get() && !ev.modifier) else { return };
        let fed = match ev.key {
            Key::Char(c) => c as char,
            Key::Space => ' ',
            Key::Enter => '\n',
            _ => return,
        };
        self.engine_key(*ev);
        self.fed.set(Some(fed));
    }

    /// Before a composition starts: `Some(why)` when the key goes to the app
    /// as typed. Otherwise hands the text before the caret to the engine,
    /// unless the app reports none or reports text older than the key the
    /// engine already saw.
    fn prepare_composition(&self, context: &ITfContext) -> Option<&'static str> {
        let client_id = self.session.borrow().client_id;
        let fed = self.fed.take();
        // A document that refuses the read lock refused the composition's
        // write lock too in every trace, and the key was lost (Firefox and
        // Electron with focus outside a text field).
        let Some(before) = composition::read_before(client_id, context) else { return Some("unreadable") };
        if before.password {
            return Some("password");
        }
        let stale = fed.is_some_and(|c| !(before.text.ends_with(c) || (c == '\n' && before.text.ends_with('\r'))));
        // Empty: the app may expose no text at all; keep the engine's own context.
        if !before.text.is_empty() && !stale {
            trace::engine_set_context(self.engine_id(), &mut self.engine.borrow_mut(), &before.text);
        }
        None
    }

    /// Commits whatever is composing (focus change, deactivation).
    fn flush(&self) {
        if !self.composing.get() {
            return;
        }
        let response = self.engine_reset("flush");
        let context = self.session.borrow().composition_context.clone();
        match context {
            Some(context) => self.apply(&context, response, false),
            None => {
                self.composing.set(false);
                self.hide_candidates();
            }
        }
    }

    fn deactivate(&self) {
        self.flush();
        // Take the sinks and window out first: unadvising and DestroyWindow call
        // into TSF and the window procedure while no borrow is held. The
        // composition stays: the flush above may still be a queued session.
        let s = {
            let mut s = self.session.borrow_mut();
            let composition = s.composition.take();
            let composition_context = s.composition_context.take();
            let taken = std::mem::take(&mut *s);
            s.composition = composition;
            s.composition_context = composition_context;
            taken
        };
        if let Some(tm) = s.thread_mgr {
            if s.key_sink_advised {
                if let Ok(km) = tm.cast::<ITfKeystrokeMgr>() {
                    let _ = unsafe { km.UnadviseKeyEventSink(s.client_id) };
                }
            }
            if let (Some(cookie), Ok(source)) = (s.thread_mgr_cookie, tm.cast::<ITfSource>()) {
                let _ = unsafe { source.UnadviseSink(cookie) };
            }
        }
        drop(s.candidates);
    }

    fn activate(&self, thread_mgr: &ITfThreadMgr, client_id: u32) -> windows::core::Result<()> {
        {
            let mut s = self.session.borrow_mut();
            s.thread_mgr = Some(thread_mgr.clone());
            s.client_id = client_id;
        }
        let source: ITfSource = thread_mgr.cast()?;
        let cookie = unsafe { source.AdviseSink(&ITfThreadMgrEventSink::IID, &self.to_interface::<ITfThreadMgrEventSink>())? };
        self.session.borrow_mut().thread_mgr_cookie = Some(cookie);

        let km: ITfKeystrokeMgr = thread_mgr.cast()?;
        unsafe { km.AdviseKeyEventSink(client_id, &self.to_interface::<ITfKeyEventSink>(), true)? };
        self.session.borrow_mut().key_sink_advised = true;

        let cats: ITfCategoryMgr = unsafe { CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)? };
        let atoms = unsafe { Atoms { input: cats.RegisterGUID(&GUID_ATTR_INPUT)?, focused: cats.RegisterGUID(&GUID_ATTR_FOCUSED)? } };
        self.session.borrow_mut().atoms = atoms;

        let window = CandidateWindow::new()?;
        self.session.borrow_mut().candidates = Some(window);
        Ok(())
    }
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(&self, thread_mgr: Ref<ITfThreadMgr>, client_id: u32) -> windows::core::Result<()> {
        self.ActivateEx(thread_mgr, client_id, 0)
    }

    fn Deactivate(&self) -> windows::core::Result<()> {
        log("Deactivate");
        trace::emit("deactivate", || json!({ "composing": self.composing.get() }));
        self.deactivate();
        Ok(())
    }
}

impl ITfTextInputProcessorEx_Impl for TextService_Impl {
    fn ActivateEx(&self, thread_mgr: Ref<ITfThreadMgr>, client_id: u32, flags: u32) -> windows::core::Result<()> {
        trace::refresh();
        log(&format!("ActivateEx flags={flags:#x}"));
        let thread_mgr = thread_mgr.ok()?;
        trace::emit("activate_ex", || {
            json!({ "flags": format!("{flags:#x}"), "client_id": client_id, "compartments": compartments(Some(thread_mgr), None) })
        });
        if trace::enabled() && !self.announced.replace(true) {
            trace::engine_new(self.engine_id(), self.engine.borrow().describe());
        }
        let result = self.activate(thread_mgr, client_id);
        if let Err(e) = &result {
            log(&format!("Activate failed: {e}"));
            self.deactivate();
        }
        trace::emit("activate_result", || match &result {
            Ok(()) => json!({ "hr": "S_OK" }),
            Err(e) => json!({ "hr": trace::hr(e.code()), "msg": e.message(), "stack": trace::stack() }),
        });
        result
    }
}

impl TextService_Impl {
    fn key_event(&self, kind: &str, context: &Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM, ev: Option<&KeyEvent>, (eat, why): (bool, &str)) {
        trace::emit(kind, || {
            let tm = self.session.borrow().thread_mgr.clone();
            json!({
                "key": key_info(wparam, lparam),
                "mapped": ev,
                "eat": eat,
                "why": why,
                "composing": self.composing.get(),
                "has_context": context.is_some(),
                "compartments": compartments(tm.as_ref(), context.as_ref()),
            })
        });
    }

    /// Key-up and preserved-key handlers: never eaten, only recorded.
    fn passive(&self, kind: &str, context: &Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> windows::core::Result<BOOL> {
        self.key_event(kind, context, wparam, lparam, None, (false, "not_handled_by_design"));
        Ok(false.into())
    }
}

impl ITfKeyEventSink_Impl for TextService_Impl {
    fn OnSetFocus(&self, foreground: BOOL) -> windows::core::Result<()> {
        trace::emit("key_sink_set_focus", || json!({ "foreground": foreground.as_bool() }));
        Ok(())
    }

    fn OnTestKeyDown(&self, context: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> windows::core::Result<BOOL> {
        let ev = current_key(wparam, lparam);
        let (eat, why) = self.decide(ev.as_ref(), context.as_ref());
        self.key_event("test_key_down", &context, wparam, lparam, ev.as_ref(), (eat, why));
        if !eat {
            // TSF skips OnKeyDown for a key this declines.
            self.feed_idle(ev.as_ref());
        }
        Ok(eat.into())
    }

    fn OnTestKeyUp(&self, context: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> windows::core::Result<BOOL> {
        self.passive("test_key_up", &context, wparam, lparam)
    }

    fn OnKeyDown(&self, context: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> windows::core::Result<BOOL> {
        let ev = current_key(wparam, lparam);
        let (eat, why) = self.decide(ev.as_ref(), context.as_ref());
        self.key_event("key_down", &context, wparam, lparam, ev.as_ref(), (eat, why));
        let Some(ev) = ev.filter(|_| eat) else {
            self.feed_idle(ev.as_ref());
            return Ok(false.into());
        };
        let Some(context) = context.as_ref() else {
            trace::emit("key_down_result", || json!({ "handled": false, "why": "no_context" }));
            return Ok(false.into());
        };
        trace::emit("window", || window_info(Some(context)));
        let was_composing = self.composing.get();
        // Returning false hands the key on to the app as typed.
        if let Some(why) = (!was_composing).then(|| self.prepare_composition(context)).flatten() {
            trace::emit("key_down_result", || json!({ "handled": false, "why": why }));
            return Ok(false.into());
        }
        // Ctrl+Space etc. commit and reach the app as a shortcut (spec: 조합키).
        let is_space = ev.key == Key::Space && !ev.modifier;
        let mut response = self.engine_key(ev);
        // Space commits (D5, handled=false) and would reach the app as a
        // separate key that some editors drop; insert it with the commit.
        let space_folded = is_space && was_composing && !response.commit.is_empty();
        if space_folded {
            response.commit.push(' ');
            response.handled = true;
        }
        let handled = response.handled;
        // No vk here: OutputDebugString runs with tracing off, and vk is the typed letter.
        log(&format!("KeyDown handled={handled} commit_len={} preedit={}", response.commit.chars().count(), response.preedit.is_some()));
        // Synchronous so a commit lands in the document before TSF hands an
        // un-eaten Space/Enter on to the app.
        self.apply(context, response, true);
        trace::emit("key_down_result", || json!({ "handled": handled, "space_folded": space_folded }));
        Ok(handled.into())
    }

    fn OnKeyUp(&self, context: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> windows::core::Result<BOOL> {
        self.passive("key_up", &context, wparam, lparam)
    }

    fn OnPreservedKey(&self, context: Ref<ITfContext>, guid: *const GUID) -> windows::core::Result<BOOL> {
        trace::emit("preserved_key", || json!({ "guid": unsafe { guid.as_ref() }.map(|g| format!("{g:?}")), "has_context": context.is_some() }));
        Ok(false.into())
    }
}

impl ITfThreadMgrEventSink_Impl for TextService_Impl {
    fn OnInitDocumentMgr(&self, doc: Ref<ITfDocumentMgr>) -> windows::core::Result<()> {
        trace::emit("doc_init", || json!({ "doc": doc.is_some() }));
        Ok(())
    }

    fn OnUninitDocumentMgr(&self, doc: Ref<ITfDocumentMgr>) -> windows::core::Result<()> {
        trace::emit("doc_uninit", || json!({ "doc": doc.is_some() }));
        Ok(())
    }

    fn OnSetFocus(&self, focus: Ref<ITfDocumentMgr>, previous: Ref<ITfDocumentMgr>) -> windows::core::Result<()> {
        trace::emit("thread_focus", || {
            let top = focus.as_ref().and_then(|d| unsafe { d.GetTop() }.ok());
            let tm = self.session.borrow().thread_mgr.clone();
            json!({
                "focus": focus.is_some(),
                "previous": previous.is_some(),
                "top_context": top.is_some(),
                "window": window_info(top.as_ref()),
                "compartments": compartments(tm.as_ref(), top.as_ref()),
                "composing": self.composing.get(),
            })
        });
        self.flush();
        // The engine's context came from the previous document's commits.
        trace::engine_set_context(self.engine_id(), &mut self.engine.borrow_mut(), "");
        self.fed.set(None);
        Ok(())
    }

    fn OnPushContext(&self, context: Ref<ITfContext>) -> windows::core::Result<()> {
        trace::emit("context_push", || json!({ "context": context.is_some() }));
        Ok(())
    }

    fn OnPopContext(&self, context: Ref<ITfContext>) -> windows::core::Result<()> {
        trace::emit("context_pop", || json!({ "context": context.is_some() }));
        Ok(())
    }
}

impl ITfCompositionSink_Impl for TextService_Impl {
    /// The app ended our composition (click elsewhere, its own commit). The
    /// preedit may show raw keys (caret inside a segment), so the engine's
    /// commit is written over it before our state and the underline go.
    fn OnCompositionTerminated(&self, ec: u32, composition: Ref<ITfComposition>) -> windows::core::Result<()> {
        // The stack names the caller that ended the composition. Module names
        // only here (no text), so it also reaches OutputDebugString with tracing off.
        log(&format!("OnCompositionTerminated (app ended our composition) ec={ec:#x} stack: {}", trace::stack_modules()));
        trace::emit("composition_terminated", || {
            let tm = self.session.borrow().thread_mgr.clone();
            let context = self.session.borrow().composition_context.clone();
            json!({
                "ec": ec,
                "composition": composition.is_some(),
                "composing": self.composing.get(),
                "has_context": context.is_some(),
                "stack": trace::stack(),
                "window": window_info(context.as_ref()),
                "compartments": compartments(tm.as_ref(), context.as_ref()),
            })
        });
        let commit = self.engine_reset("terminated").commit;
        self.composing.set(false);
        let context = self.session.borrow().composition_context.clone();
        self.set_composition(None, None);
        self.hide_candidates();
        if let (Some(composition), Some(context)) = (composition.as_ref(), context) {
            let cleared = unsafe {
                composition.GetRange().and_then(|range| {
                    if !commit.is_empty() {
                        range.SetText(ec, 0, &commit.encode_utf16().collect::<Vec<_>>())?;
                    }
                    context.GetProperty(&GUID_PROP_ATTRIBUTE).and_then(|p| p.Clear(ec, &range))
                })
            };
            if let Err(e) = cleared {
                log(&format!("OnCompositionTerminated: clearing attribute: {e}"));
            }
        }
        Ok(())
    }
}

impl ITfDisplayAttributeProvider_Impl for TextService_Impl {
    fn EnumDisplayAttributeInfo(&self) -> windows::core::Result<IEnumTfDisplayAttributeInfo> {
        Ok(display_attribute::enumerate())
    }

    fn GetDisplayAttributeInfo(&self, guid: *const GUID) -> windows::core::Result<ITfDisplayAttributeInfo> {
        let guid = unsafe { guid.as_ref() }.ok_or(windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))?;
        display_attribute::info(guid)
    }
}
