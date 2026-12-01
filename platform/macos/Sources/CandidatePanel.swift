import Cocoa

/// Own candidate popup for the focused segment (D8 up/down). Never activates, so
/// the app keeps focus. Paged by 9 like platform/windows/src/candidate_window.rs.
final class CandidatePanel {
    static let shared = CandidatePanel()
    private static let pageSize = 9

    private let panel: NSPanel
    private let label = NSTextField(labelWithString: "")

    private init() {
        panel = NSPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: true)
        panel.level = .popUpMenu
        panel.isFloatingPanel = true
        panel.hidesOnDeactivate = false
        panel.ignoresMouseEvents = true
        panel.hasShadow = true
        panel.backgroundColor = .windowBackgroundColor
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        label.maximumNumberOfLines = 0
        label.lineBreakMode = .byClipping
        panel.contentView = label
    }

    /// Line rectangle of the last placement, reused when the app reports none.
    private var lastAnchor: NSRect?

    func show(_ segment: FfiSegment, anchor: NSRect?) {
        guard let anchor = anchor ?? lastAnchor else { hide(); return }
        lastAnchor = anchor
        let total = segment.candidates.count
        let selected = min(Int(segment.selected), total - 1)
        let start = selected / Self.pageSize * Self.pageSize
        let end = min(start + Self.pageSize, total)
        let font = NSFont.systemFont(ofSize: 15)
        let rows = NSMutableAttributedString()
        for i in start..<end {
            let c = segment.candidates[i]
            let line = "\(i - start + 1)  \(c.text)  \(Self.tag(c.lang))" + (i < end - 1 || total > Self.pageSize ? "\n" : "")
            var attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: NSColor.labelColor]
            if i == selected {
                attrs[.backgroundColor] = NSColor.selectedContentBackgroundColor
                attrs[.foregroundColor] = NSColor.alternateSelectedControlTextColor
            }
            rows.append(NSAttributedString(string: line, attributes: attrs))
        }
        if total > Self.pageSize {
            rows.append(NSAttributedString(string: "\(selected + 1)/\(total)", attributes: [
                .font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.secondaryLabelColor,
            ]))
        }
        label.attributedStringValue = rows
        let size = label.fittingSize
        let frame = NSRect(x: 0, y: 0, width: size.width + 12, height: size.height + 8)
        label.frame = frame.insetBy(dx: 6, dy: 4)
        // Screen coordinates, origin bottom-left: sit just under the line rectangle.
        var origin = NSPoint(x: anchor.minX, y: anchor.minY - frame.height - 2)
        if let screen = NSScreen.screens.first(where: { $0.frame.contains(NSPoint(x: anchor.minX, y: anchor.minY)) }) ?? NSScreen.main {
            let visible = screen.visibleFrame
            origin.x = min(max(origin.x, visible.minX), visible.maxX - frame.width)
            if origin.y < visible.minY { origin.y = anchor.maxY + 2 }
        }
        panel.setFrame(NSRect(origin: origin, size: frame.size), display: true)
        panel.orderFrontRegardless()
    }

    func hide() {
        panel.orderOut(nil)
    }

    private static func tag(_ lang: FfiLang) -> String {
        switch lang {
        case .en: return "en"
        case .ko: return "ko"
        case .ja: return "ja"
        }
    }
}
