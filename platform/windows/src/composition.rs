//! Writes an engine `Response` into the document inside a TSF edit session:
//! commit text, the composition (preedit) with per-segment display attributes,
//! and the candidate window position. Every TSF call here goes through
//! `trace::tsf` so a trace shows each HRESULT in order.

use serde_json::json;
use std::cell::RefCell;
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use windows::core::{implement, ComObject, IUnknown, Interface};
use windows::Win32::Foundation::RECT;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfCompositionSink, ITfContext, ITfContextComposition, ITfEditSession, ITfEditSession_Impl, ITfInputScope, ITfInsertAtSelection, ITfRange, InputScope,
    INSERT_TEXT_AT_SELECTION_FLAGS, GUID_PROP_ATTRIBUTE, GUID_PROP_INPUTSCOPE, IS_ALPHANUMERIC_PIN, IS_ALPHANUMERIC_PIN_SET, IS_NUMERIC_PASSWORD, IS_NUMERIC_PIN, IS_PASSWORD, TF_AE_NONE, TF_ANCHOR_END, TF_ANCHOR_START, TF_DEFAULT_SELECTION,
    TF_ES_ASYNCDONTCARE, TF_ES_READ, TF_ES_READWRITE, TF_ES_SYNC, TF_E_LOCKED, TF_E_SYNCHRONOUS, TF_IAS_QUERYONLY, TF_SELECTION, TF_SELECTIONSTYLE,
};

use nullime_types::{Preedit, Response};

use crate::log;
use crate::service::TextService;
use crate::trace::{self, tsf};

/// Correlates edit_session_request / _result / _begin / _end events.
static NEXT_REQ: AtomicU32 = AtomicU32::new(1);

#[implement(ITfEditSession)]
struct ApplyResponse {
    req: u32,
    // Holding the service keeps it alive until an async session runs.
    service: ComObject<TextService>,
    sink: ITfCompositionSink,
    context: ITfContext,
    response: Response,
}

impl ITfEditSession_Impl for ApplyResponse_Impl {
    fn DoEditSession(&self, ec: u32) -> windows::core::Result<()> {
        trace::emit("edit_session_begin", || json!({ "req": self.req, "ec": ec }));
        let result = apply(&self.service, &self.sink, ec, &self.context, &self.response);
        trace::emit("edit_session_end", || match &result {
            Ok(()) => json!({ "req": self.req, "ec": ec, "hr": "S_OK" }),
            Err(e) => json!({ "req": self.req, "ec": ec, "hr": trace::hr(e.code()), "msg": e.message(), "stack": trace::stack() }),
        });
        if let Err(e) = &result {
            log(&format!("DoEditSession failed: {e}; response {:?}", self.response));
        }
        result
    }
}

/// `sync` is only granted inside key handling; elsewhere TSF refuses it and the
/// session is queued instead.
///
/// The Ok value of RequestEditSession is phrSession: a refused lock arrives as
/// Ok(TF_E_SYNCHRONOUS / TF_E_LOCKED), not as Err.
pub fn request(service: ComObject<TextService>, sink: ITfCompositionSink, client_id: u32, context: &ITfContext, response: Response, sync: bool) {
    let req = NEXT_REQ.fetch_add(1, Ordering::Relaxed);
    trace::emit("edit_session_request", || {
        json!({ "req": req, "sync": sync, "commit_len": response.commit.chars().count(), "preedit": response.preedit.is_some(), "handled": response.handled })
    });
    let session: ITfEditSession = ApplyResponse { req, service, sink, context: context.clone(), response }.into();
    // Logged per attempt: hr is phrSession, so a refusal is an Ok(error code).
    let result_event = |mode: &str, flags: u32, r: &windows::core::Result<windows::core::HRESULT>| {
        trace::emit("edit_session_result", || match r {
            Ok(hr) if hr.is_err() => json!({ "req": req, "mode": mode, "flags": format!("{flags:#x}"), "hr": trace::hr(*hr), "refused": true, "stack": trace::stack() }),
            Ok(hr) => json!({ "req": req, "mode": mode, "flags": format!("{flags:#x}"), "hr": trace::hr(*hr), "refused": false }),
            Err(e) => json!({ "req": req, "mode": mode, "flags": format!("{flags:#x}"), "err": trace::err(e), "stack": trace::stack() }),
        })
    };
    if sync {
        let flags = TF_ES_READWRITE | TF_ES_SYNC;
        let r = unsafe { context.RequestEditSession(client_id, &session, flags) };
        result_event("sync", flags.0, &r);
        match r {
            Ok(hr) if hr == TF_E_SYNCHRONOUS || hr == TF_E_LOCKED => log(&format!("sync refused {hr:?}, going async")),
            Ok(hr) => {
                log(&format!("sync session hr={hr:?}"));
                return;
            }
            Err(e) => {
                log(&format!("sync RequestEditSession: {e}"));
                return;
            }
        }
    }
    let flags = TF_ES_READWRITE | TF_ES_ASYNCDONTCARE;
    let r = unsafe { context.RequestEditSession(client_id, &session, flags) };
    result_event("async", flags.0, &r);
    match r {
        Ok(hr) if hr.is_err() => log(&format!("async RequestEditSession refused: {hr:?}")),
        Ok(_) => {}
        Err(e) => log(&format!("async RequestEditSession: {e}")),
    }
}

/// UTF-16 units of text before the caret handed to the engine as context
/// (the same as platform/macos).
const CONTEXT_LEN: i32 = 32;

/// What the document holds at the caret when a composition is about to start.
#[derive(Debug, Default)]
pub struct Before {
    /// Up to `CONTEXT_LEN` UTF-16 units before the selection.
    pub text: String,
    /// The field's input scope says password or PIN (`SECRET_SCOPES`).
    pub password: bool,
}

#[implement(ITfEditSession)]
struct ReadBefore {
    context: ITfContext,
    out: Rc<RefCell<Option<Before>>>,
}

impl ITfEditSession_Impl for ReadBefore_Impl {
    fn DoEditSession(&self, ec: u32) -> windows::core::Result<()> {
        let mut selection = [TF_SELECTION::default()];
        let mut fetched = 0;
        tsf("GetSelection", unsafe { self.context.GetSelection(ec, TF_DEFAULT_SELECTION, &mut selection, &mut fetched) }, |_| json!({ "fetched": fetched }))?;
        let Some(range) = (fetched > 0).then(|| unsafe { ManuallyDrop::take(&mut selection[0].range) }).flatten() else {
            return Ok(());
        };
        let password = is_password(ec, &self.context, &range).unwrap_or_else(|e| {
            trace::emit("input_scope", || json!({ "err": trace::err(&e) }));
            false
        });
        let text = text_before(ec, &range).unwrap_or_default();
        *self.out.borrow_mut() = Some(Before { text, password });
        Ok(())
    }
}

/// Reads `Before` in a synchronous read-only session; `None` when the app
/// refuses the lock or reports no selection. Only granted inside key handling.
pub fn read_before(client_id: u32, context: &ITfContext) -> Option<Before> {
    let out = Rc::new(RefCell::new(None));
    let session: ITfEditSession = ReadBefore { context: context.clone(), out: out.clone() }.into();
    let flags = TF_ES_READ | TF_ES_SYNC;
    let r = unsafe { context.RequestEditSession(client_id, &session, flags) };
    trace::emit("read_before", || match &r {
        Ok(hr) => json!({ "hr": trace::hr(*hr), "found": out.borrow().is_some() }),
        Err(e) => json!({ "err": trace::err(e) }),
    });
    out.take()
}

/// Input scopes whose keys go to the app as typed.
const SECRET_SCOPES: [InputScope; 5] = [IS_PASSWORD, IS_NUMERIC_PASSWORD, IS_NUMERIC_PIN, IS_ALPHANUMERIC_PIN, IS_ALPHANUMERIC_PIN_SET];

fn is_password(ec: u32, context: &ITfContext, range: &ITfRange) -> windows::core::Result<bool> {
    unsafe {
        // The app owns the input scope, so it is an app property: GetProperty
        // (text-service properties) failed with E_FAIL in every traced app.
        let value = context.GetAppProperty(&GUID_PROP_INPUTSCOPE)?.GetValue(ec, range)?;
        // VT_EMPTY: the app sets no input scope.
        let Ok(unknown) = IUnknown::try_from(&value) else { return Ok(false) };
        let scope: ITfInputScope = unknown.cast()?;
        let mut scopes: *mut InputScope = std::ptr::null_mut();
        let mut count = 0u32;
        scope.GetInputScopes(&mut scopes, &mut count)?;
        if scopes.is_null() {
            return Ok(false);
        }
        let password = std::slice::from_raw_parts(scopes, count as usize).iter().any(|s| SECRET_SCOPES.contains(s));
        CoTaskMemFree(Some(scopes as *const _));
        Ok(password)
    }
}

fn text_before(ec: u32, selection: &ITfRange) -> windows::core::Result<String> {
    unsafe {
        let range = selection.Clone()?;
        range.Collapse(ec, TF_ANCHOR_START)?;
        let mut moved = 0;
        range.ShiftStart(ec, -CONTEXT_LEN, &mut moved, std::ptr::null())?;
        let mut buf = [0u16; CONTEXT_LEN as usize];
        let mut len = 0u32;
        range.GetText(ec, 0, &mut buf, &mut len)?;
        Ok(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

fn apply(service: &TextService, sink: &ITfCompositionSink, ec: u32, context: &ITfContext, response: &Response) -> windows::core::Result<()> {
    let mut composition = service.composition();
    trace::emit("apply", || {
        json!({ "ec": ec, "had_composition": composition.is_some(), "commit": response.commit, "preedit": response.preedit.as_ref().map(preedit_text), "cursor": response.preedit.as_ref().map(|p| p.cursor), "expanded": response.preedit.as_ref().and_then(|p| p.expanded) })
    });
    if !response.commit.is_empty() || response.preedit.is_none() {
        match composition.take() {
            Some(c) => end_composition(ec, context, &c, &response.commit)?,
            None if !response.commit.is_empty() => insert_at_selection(ec, context, &response.commit)?,
            None => {}
        }
        service.set_composition(None, None);
    }
    let Some(preedit) = &response.preedit else {
        service.hide_candidates();
        return Ok(());
    };
    let composition = match composition {
        Some(c) => c,
        None => start_composition(ec, context, sink)?,
    };
    // Stored before any further call can fail, so a later key still ends it.
    service.set_composition(Some(composition.clone()), Some(context.clone()));
    let range = tsf("GetRange", unsafe { composition.GetRange() }, |_| json!({}))?;
    let text = preedit_text(preedit);
    tsf("SetText", unsafe { range.SetText(ec, 0, &utf16(&text)) }, |_| json!({ "flags": 0, "text": text, "utf16_len": utf16(&text).len() }))?;
    let focused = mark_segments(ec, context, &range, preedit, service.atoms())?;
    set_caret_at(ec, context, &range, utf16_cursor(preedit))?;
    match text_rect(ec, context, &focused) {
        Ok(rect) => service.show_candidates(&preedit.segments[preedit.focused], rect),
        // TS_E_NOLAYOUT and friends: the app has no layout yet; keep the old spot.
        Err(e) => log(&format!("GetTextExt: {e}")),
    }
    Ok(())
}

fn preedit_text(preedit: &Preedit) -> String {
    preedit.segments.iter().map(|s| s.text.as_str()).collect()
}

/// UTF-16 offset of `preedit.cursor` (a char offset) in the preedit text.
fn utf16_cursor(preedit: &Preedit) -> i32 {
    preedit.segments.iter().flat_map(|s| s.text.chars()).take(preedit.cursor).map(|c| c.len_utf16() as i32).sum()
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn start_composition(ec: u32, context: &ITfContext, sink: &ITfCompositionSink) -> windows::core::Result<ITfComposition> {
    unsafe {
        let insert: ITfInsertAtSelection = tsf("QueryInterface(ITfInsertAtSelection)", context.cast(), |_| json!({}))?;
        // QUERYONLY: the empty range at the caret (or over the selection) without editing.
        let range = tsf("InsertTextAtSelection", insert.InsertTextAtSelection(ec, TF_IAS_QUERYONLY, &[]), |_| json!({ "flags": "TF_IAS_QUERYONLY" }))?;
        let cc: ITfContextComposition = tsf("QueryInterface(ITfContextComposition)", context.cast(), |_| json!({}))?;
        tsf("StartComposition", cc.StartComposition(ec, &range, sink), |_| json!({}))
    }
}

/// Replaces the preedit with `commit`, drops the underline, parks the caret
/// after it and closes the composition. EndComposition from the owner does not
/// call back OnCompositionTerminated.
fn end_composition(ec: u32, context: &ITfContext, composition: &ITfComposition, commit: &str) -> windows::core::Result<()> {
    unsafe {
        let range = tsf("GetRange", composition.GetRange(), |_| json!({}))?;
        tsf("SetText", range.SetText(ec, 0, &utf16(commit)), |_| json!({ "flags": 0, "text": commit, "utf16_len": utf16(commit).len(), "purpose": "commit" }))?;
        let property = tsf("GetProperty(GUID_PROP_ATTRIBUTE)", context.GetProperty(&GUID_PROP_ATTRIBUTE), |_| json!({}))?;
        tsf("Clear(GUID_PROP_ATTRIBUTE)", property.Clear(ec, &range), |_| json!({}))?;
        set_caret(ec, context, &range)?;
        tsf("EndComposition", composition.EndComposition(ec), |_| json!({}))
    }
}

fn insert_at_selection(ec: u32, context: &ITfContext, text: &str) -> windows::core::Result<()> {
    unsafe {
        let insert: ITfInsertAtSelection = tsf("QueryInterface(ITfInsertAtSelection)", context.cast(), |_| json!({}))?;
        let range = tsf(
            "InsertTextAtSelection",
            insert.InsertTextAtSelection(ec, INSERT_TEXT_AT_SELECTION_FLAGS(0), &utf16(text)),
            |_| json!({ "flags": 0, "text": text, "purpose": "commit" }),
        )?;
        set_caret(ec, context, &range)
    }
}

/// Sets GUID_PROP_ATTRIBUTE per segment and returns the focused segment's range.
fn mark_segments(ec: u32, context: &ITfContext, range: &ITfRange, preedit: &Preedit, atoms: crate::service::Atoms) -> windows::core::Result<ITfRange> {
    unsafe {
        let property = tsf("GetProperty(GUID_PROP_ATTRIBUTE)", context.GetProperty(&GUID_PROP_ATTRIBUTE), |_| json!({}))?;
        let mut focused = tsf("Clone", range.Clone(), |_| json!({}))?;
        let mut start = 0i32;
        for (i, segment) in preedit.segments.iter().enumerate() {
            let len = segment.text.encode_utf16().count() as i32;
            let r = tsf("Clone", range.Clone(), |_| json!({}))?;
            tsf("Collapse", r.Collapse(ec, TF_ANCHOR_START), |_| json!({ "anchor": "start", "segment": i }))?;
            let mut moved = 0;
            let shifted = r.ShiftEnd(ec, start + len, &mut moved, std::ptr::null());
            tsf("ShiftEnd", shifted, |_| json!({ "segment": i, "count": start + len, "moved": moved }))?;
            let shifted = r.ShiftStart(ec, start, &mut moved, std::ptr::null());
            tsf("ShiftStart", shifted, |_| json!({ "segment": i, "count": start, "moved": moved }))?;
            let atom = if i == preedit.focused { atoms.focused } else { atoms.input };
            let set = property.SetValue(ec, &r, &VARIANT::from(atom as i32));
            tsf("SetValue(GUID_PROP_ATTRIBUTE)", set, |_| json!({ "segment": i, "start": start, "len": len, "atom": atom, "focused": i == preedit.focused }))?;
            if i == preedit.focused {
                focused = r;
            }
            start += len;
        }
        Ok(focused)
    }
}

fn set_caret(ec: u32, context: &ITfContext, range: &ITfRange) -> windows::core::Result<()> {
    set_caret_at(ec, context, range, i32::MAX)
}

/// Collapses the caret to `utf16_offset` code units into `range` (the end when
/// it is past it).
fn set_caret_at(ec: u32, context: &ITfContext, range: &ITfRange, utf16_offset: i32) -> windows::core::Result<()> {
    unsafe {
        let caret = tsf("Clone", range.Clone(), |_| json!({}))?;
        if utf16_offset == i32::MAX {
            tsf("Collapse", caret.Collapse(ec, TF_ANCHOR_END), |_| json!({ "anchor": "end", "purpose": "caret" }))?;
        } else {
            tsf("Collapse", caret.Collapse(ec, TF_ANCHOR_START), |_| json!({ "anchor": "start", "purpose": "caret" }))?;
            let mut moved = 0;
            let shifted = caret.ShiftEnd(ec, utf16_offset, &mut moved, std::ptr::null());
            tsf("ShiftEnd", shifted, |_| json!({ "count": utf16_offset, "moved": moved, "purpose": "caret" }))?;
            tsf("Collapse", caret.Collapse(ec, TF_ANCHOR_END), |_| json!({ "anchor": "end", "purpose": "caret", "offset": utf16_offset }))?;
        }
        let mut selection = TF_SELECTION {
            range: ManuallyDrop::new(Some(caret)),
            style: TF_SELECTIONSTYLE { ase: TF_AE_NONE, fInterimChar: false.into() },
        };
        let result = context.SetSelection(ec, std::slice::from_ref(&selection));
        ManuallyDrop::drop(&mut selection.range);
        tsf("SetSelection", result, |_| json!({ "ase": "TF_AE_NONE", "interim": false }))
    }
}

fn text_rect(ec: u32, context: &ITfContext, range: &ITfRange) -> windows::core::Result<RECT> {
    let mut rect = RECT::default();
    let mut clipped = Default::default();
    let view = tsf("GetActiveView", unsafe { context.GetActiveView() }, |_| json!({}))?;
    let r = unsafe { view.GetTextExt(ec, range, &mut rect, &mut clipped) };
    tsf("GetTextExt", r, |_| json!({ "rect": [rect.left, rect.top, rect.right, rect.bottom], "clipped": clipped.as_bool() }))?;
    Ok(rect)
}