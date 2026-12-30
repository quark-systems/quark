import QuarkKit
import QuarkUI
import SwiftUI

/// How a project is named anywhere: its icon in its colour, then its name.
struct ProjectLabel: View {
    @Environment(LiveQuark.self) private var live
    let id: String
    var fallback: String?

    var body: some View {
        let p = live.project(id)
        HStack(spacing: 6) {
            ProjectMark(icon: p?.icon, color: p?.iconColor)
            Text(p?.name ?? fallback ?? "Project").lineLimit(1)
        }
    }
}

/// The glyph and colour people picked on the desktop (app/src/ui/projectIcons.tsx), as SF Symbols.
struct ProjectMark: View {
    var icon: String?
    var color: String?

    static let symbols: [String: String] = [
        "cube": "cube", "server": "server.rack", "database": "cylinder.split.1x2", "chart": "chart.bar", "pulse": "waveform.path.ecg",
        "cloud": "cloud", "globe": "globe", "terminal": "terminal", "code": "chevron.left.forwardslash.chevron.right",
        "branch": "arrow.triangle.branch", "bug": "ladybug", "shield": "shield", "key": "key", "bolt": "bolt", "flask": "flask",
        "book": "book.closed", "inbox": "tray", "bell": "bell", "rocket": "paperplane", "wrench": "wrench", "gear": "gearshape",
        "layers": "square.3.layers.3d", "grid": "square.grid.2x2", "home": "house", "folder": "folder", "star": "star", "flag": "flag",
        "people": "person.2", "chat": "bubble.left", "card": "creditcard", "cart": "cart", "phone": "iphone", "camera": "video",
        "music": "music.note", "heart": "heart", "leaf": "leaf", "map": "map",
    ]
    static let colors: [String: Color] = [
        "slate": .secondary, "accent": .blue, "violet": .purple, "cyan": .cyan, "green": .green, "yellow": .yellow, "red": .red,
    ]

    var body: some View {
        Image(systemName: icon.flatMap { Self.symbols[$0] } ?? "cube")
            .foregroundStyle(color.flatMap { Self.colors[$0] } ?? .secondary)
            .accessibilityHidden(true)
    }
}

/// A state's dot, with its word for VoiceOver.
struct ToneDot: View {
    let tone: Tone
    var body: some View {
        Circle().fill(tone.color).frame(width: 9, height: 9).accessibilityLabel(tone.label)
    }
}

/// Markdown as agents write it: paragraphs, lists and headings, with code in its own box.
struct Prose: View {
    let text: String

    enum Block: Equatable { case text(String), heading(String), code(String) }

    static func blocks(_ text: String) -> [Block] {
        var out: [Block] = [], lines: [String] = [], fence: String?
        func flush() {
            let s = lines.joined(separator: "\n")
            if fence != nil { out.append(.code(s)) } else {
                let t = s.trimmingCharacters(in: .newlines)
                if !t.isEmpty { out.append(.text(t)) }
            }
            lines = []
        }
        for line in text.components(separatedBy: "\n") {
            let bare = line.trimmingCharacters(in: .whitespaces)
            if let open = fence {
                if bare.hasPrefix(open), bare.allSatisfy({ $0 == "`" || $0 == "~" }) { flush(); fence = nil } else { lines.append(line) }
            } else if bare.hasPrefix("```") || bare.hasPrefix("~~~") {
                flush()
                fence = String(bare.prefix { $0 == bare.first })
            } else if let end = line.firstIndex(of: " "), line[..<end].allSatisfy({ $0 == "#" }), (1...6).contains(line[..<end].count) {
                flush()
                out.append(.heading(String(line[end...]).trimmingCharacters(in: .whitespaces)))
            } else if bare.isEmpty {
                flush()
            } else {
                lines.append(bullet(line))
            }
        }
        flush()
        return out
    }

    /// A list line with a real bullet for its dash or star.
    private static func bullet(_ line: String) -> String {
        let rest = line.drop { $0 == " " || $0 == "\t" }
        guard ["- ", "* ", "+ "].contains(where: rest.hasPrefix) else { return line }
        return line.prefix(line.count - rest.count) + "• " + rest.dropFirst(2)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(Self.blocks(text).enumerated()), id: \.offset) { _, block in
                switch block {
                case let .text(s): Text(Self.inline(s))
                case let .heading(s): Text(Self.inline(s)).font(.headline)
                case let .code(s):
                    ScrollView(.horizontal) { Text(s).font(.system(.footnote, design: .monospaced)).padding(10) }
                        .background(.quaternary.opacity(0.5), in: .rect(cornerRadius: 8))
                }
            }
        }
        .textSelection(.enabled)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    static func inline(_ s: String) -> AttributedString {
        (try? AttributedString(markdown: s, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))) ?? AttributedString(s)
    }
}

/// How something just sent is doing, until it arrives.
struct Sending: View {
    @Environment(LiveQuark.self) private var live
    let item: Outbox.Item

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let why = item.failure {
                Label(why, systemImage: "exclamationmark.triangle").foregroundStyle(.red)
                HStack {
                    Button("Send again") { live.outbox.retry(item.id) }
                    Button("Discard", role: .destructive) { live.outbox.discard(item.id) }
                }
                .buttonStyle(.bordered).controlSize(.small)
            } else {
                HStack(spacing: 6) {
                    ProgressView().controlSize(.mini)
                    Text(live.outbox.isWaking ? "Waking Quark, then sending…" : "Sending…").foregroundStyle(.secondary)
                }
            }
        }
        .font(.footnote)
    }
}

/// The box to write to an agent in.
struct Composer: View {
    let prompt: String
    /// Whether it took the text. The field keeps it when it did not.
    let send: (String) -> Bool
    @State private var text = ""

    var body: some View {
        HStack(alignment: .bottom, spacing: 8) {
            TextField(prompt, text: $text, axis: .vertical)
                .lineLimit(1...6)
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(.background.secondary, in: .rect(cornerRadius: 20))
                .accessibilityIdentifier("composer")
            Button {
                if send(text) { text = "" }
            } label: {
                Image(systemName: "arrow.up.circle.fill").font(.system(size: 32))
            }
            .disabled(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            .accessibilityLabel("Send")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.bar)
    }
}
