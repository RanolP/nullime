import Cocoa
import InputMethodKit
import os

/// NSLog arguments show as <private> in the unified log; this does not.
private let engineLog = Logger(subsystem: "dev.nullime.inputmethod", category: "engine")

private let notFound = NSRange(location: NSNotFound, length: NSNotFound)
/// UTF-16 units of text before the caret handed to the engine as context.
private let contextLength = 32

/// One controller per client connection. Mirrors platform/windows/src/service.rs.
@objc(NullIMEInputController)
class InputController: IMKInputController {
    private let engine = NullEngine()
    private var lastEngineStatus = ""
    /// Mirrors `Response.preedit != nil` of the last engine reply (see TextService::decide).
    private var composing = false
    /// The previous key went to the app and the engine saw it, so the engine's
    /// context is newer than the client's text, which some apps report before
    /// that key lands (preview showed `:ㅂ` while the commit read `:q`).
    private var engineSawLastKey = false
    /// Caret when that key was fed; a caret elsewhere means a click moved it.
    private var fedCaret = NSNotFound

    override func recognizedEvents(_ sender: Any!) -> Int {
        Int(NSEvent.EventTypeMask.keyDown.rawValue)
    }

    override func handle(_ event: NSEvent!, client sender: Any!) -> Bool {
        defer {
            let status = engineStatus()
            if status != lastEngineStatus {
                engineLog.notice("NullIME: \(status, privacy: .public)")
                lastEngineStatus = status
            }
        }
        guard let event, event.type == .keyDown, let client = sender as? (IMKTextInput & NSObjectProtocol) else { return false }
        // Password fields turn on secure event input. NullIME is ASCII-capable
        // (Latn in its repertoire), so macOS keeps it selected there; type the
        // keys as they are instead of composing.
        if IsSecureEventInputEnabled() {
            if composing { flush(client) }
            return false
        }
        let flags = event.modifierFlags
        guard let ev = mapKeycode(
            keycode: event.keyCode,
            shift: flags.contains(.shift),
            control: flags.contains(.control),
            option: flags.contains(.option),
            command: flags.contains(.command)
        ) else { return false }
        guard decide(ev) else {
            // The app gets this key, but the engine still learns what now sits
            // before the cursor (`:` attaches the next word: vim `:q`). Apps
            // that cannot report their text (terminals) depend on this.
            engineSawLastKey = !composing && !ev.modifier && isIdleContextKey(ev.key)
            if engineSawLastKey {
                _ = engine.key(ev: ev)
                fedCaret = client.selectedRange().location
            }
            return false
        }

        let wasComposing = composing
        let caret = client.selectedRange().location
        let caretKept = engineSawLastKey && fedCaret != NSNotFound && (caret == fedCaret || caret == fedCaret + 1)
        if !wasComposing && !caretKept { setContext(from: client) }
        engineSawLastKey = false
        var response = engine.key(ev: ev)
        // Space commits (D5, handled=false) and would reach the app as a separate
        // key that some editors drop; insert it with the commit and eat the key.
        if wasComposing, case .space = ev.key, !ev.modifier, !response.commit.isEmpty {
            response = FfiResponse(handled: true, commit: response.commit + " ", preedit: response.preedit)
        }
        apply(response, wasComposing: wasComposing, client: client)
        return response.handled
    }

    /// Whether the engine wants this key. Idle, only plain letters start a
    /// composition; digits, symbols and everything else go straight to the app.
    private func decide(_ ev: FfiKeyEvent) -> Bool {
        if composing { return true }
        guard case .char(let code) = ev.key, !ev.modifier else { return false }
        return (UInt8(ascii: "a")...UInt8(ascii: "z")).contains(code)
    }

    private func isIdleContextKey(_ key: FfiKey) -> Bool {
        switch key {
        case .char, .space, .enter: return true
        default: return false
        }
    }

    private func setContext(from client: IMKTextInput) {
        let caret = client.selectedRange()
        guard caret.location != NSNotFound else { return }
        let start = max(0, caret.location - contextLength)
        let range = NSRange(location: start, length: caret.location - start)
        guard range.length > 0 else { engine.setContext(beforeCursor: ""); return }
        // nil: the app cannot tell us; keep the context the engine built from its own commits.
        if let text = client.attributedSubstring(from: range)?.string { engine.setContext(beforeCursor: text) }
    }

    private func apply(_ response: FfiResponse, wasComposing: Bool, client: IMKTextInput) {
        composing = response.preedit != nil
        if !response.commit.isEmpty {
            client.insertText(response.commit, replacementRange: notFound)
        }
        guard let preedit = response.preedit else {
            if wasComposing && response.commit.isEmpty {
                client.setMarkedText("", selectionRange: NSRange(location: 0, length: 0), replacementRange: notFound)
            }
            CandidatePanel.shared.hide()
            return
        }
        let text = NSMutableAttributedString()
        for (i, segment) in preedit.segments.enumerated() {
            let style: NSUnderlineStyle = i == Int(preedit.focused) ? .thick : .single
            text.append(NSAttributedString(string: segment.text, attributes: [
                .underlineStyle: style.rawValue,
                .markedClauseSegment: i,
            ]))
        }
        var caret = preedit.segments.flatMap { $0.text.unicodeScalars }.prefix(Int(preedit.cursor)).reduce(0) { $0 + $1.utf16.count }
        // Terminals (Rex, on Ghostty's renderer) draw the marked text without the
        // selectionRange caret, so a caret moved inside the composition was
        // invisible. Draw it as a glyph; at the end, the app's own caret suffices.
        var marker: Int?
        if caret < text.length {
            let attrs = text.attributes(at: caret, effectiveRange: nil)
            text.insert(NSAttributedString(string: Self.caretGlyph, attributes: attrs), at: caret)
            marker = caret
            caret += (Self.caretGlyph as NSString).length
        }
        client.setMarkedText(text, selectionRange: NSRange(location: caret, length: 0), replacementRange: notFound)
        showCandidates(preedit, marker: marker, client: client)
    }

    private static let caretGlyph = "│"

    private func showCandidates(_ preedit: FfiPreedit, marker: Int?, client: IMKTextInput) {
        let focused = min(Int(preedit.focused), preedit.segments.count - 1)
        let segment = preedit.segments[focused]
        guard !segment.candidates.isEmpty else { CandidatePanel.shared.hide(); return }
        // The index is relative to the marked text (IMKTextInput.h: "relative to
        // the inline session"), not a document offset. Some apps answer .zero
        // for an index past the first character; fall back to the start of
        // the marked text, then to the panel's last position.
        var before = preedit.segments[..<focused].reduce(0) { $0 + $1.text.utf16.count }
        if let marker, marker < before { before += (Self.caretGlyph as NSString).length }
        var lineRect = NSRect.zero
        _ = client.attributes(forCharacterIndex: before, lineHeightRectangle: &lineRect)
        if lineRect == .zero && before > 0 {
            _ = client.attributes(forCharacterIndex: 0, lineHeightRectangle: &lineRect)
        }
        CandidatePanel.shared.show(segment, anchor: lineRect == .zero ? nil : lineRect)
    }

    /// The app ended the composition, or focus is leaving: commit what the engine has.
    private func flush(_ client: IMKTextInput?) {
        let wasComposing = composing
        let response = engine.reset()
        composing = false
        engineSawLastKey = false
        CandidatePanel.shared.hide()
        guard let client, wasComposing else { return }
        if !response.commit.isEmpty {
            client.insertText(response.commit, replacementRange: notFound)
        } else {
            client.setMarkedText("", selectionRange: NSRange(location: 0, length: 0), replacementRange: notFound)
        }
    }

    override func commitComposition(_ sender: Any!) {
        flush((sender as? IMKTextInput) ?? client())
    }

    override func deactivateServer(_ sender: Any!) {
        flush((sender as? IMKTextInput) ?? client())
        super.deactivateServer(sender)
    }
}
