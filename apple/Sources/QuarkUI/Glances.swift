import QuarkKit
import SwiftUI

// What the Needs you and Projects widgets show, on every device.

/// A widget's own title.
public struct GlanceHeader: View {
    let title: String

    public init(_ title: String) { self.title = title }

    public var body: some View {
        HStack(spacing: 4) {
            // A Home Screen names the app under its widget.
            #if os(macOS)
            Image(systemName: "atom").font(.caption)
            #endif
            Text(title).font(.caption.weight(.semibold))
        }
        .foregroundStyle(.secondary)
    }
}

/// How many things wait on the person, and the first.
public struct NeedsYouCount: View {
    let waiting: Int
    let first: AttentionItem?
    let asOf: String?

    public init(waiting: Int, first: AttentionItem?, asOf: String? = nil) {
        self.waiting = waiting
        self.first = first
        self.asOf = asOf
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            GlanceHeader("Needs you")
            Spacer(minLength: 0)
            Text("\(waiting)")
                .font(.system(size: 40, weight: .semibold).monospacedDigit())
                .foregroundStyle(waiting == 0 ? Color.secondary : Tone.needsYou.color)
            Text(first?.title ?? "Nothing needs you")
                .font(.caption).foregroundStyle(.secondary).lineLimit(2).privacySensitive(first != nil)
            if let asOf { Text(asOf).font(.caption2).foregroundStyle(.secondary).lineLimit(1) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// What waits on the person, oldest first.
public struct NeedsYouList: View {
    let items: [AttentionItem]
    let waiting: Int
    let most: Int
    let now: Date
    let asOf: String?
    let link: (AttentionItem) -> URL

    public init(_ items: [AttentionItem], waiting: Int, most: Int, now: Date, asOf: String? = nil, link: @escaping (AttentionItem) -> URL) {
        self.items = items
        self.waiting = waiting
        self.most = most
        self.now = now
        self.asOf = asOf
        self.link = link
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                GlanceHeader("Needs you")
                Spacer()
                if waiting > 0 {
                    Text("\(waiting)").font(.headline.monospacedDigit()).foregroundStyle(Tone.needsYou.color)
                }
            }
            if items.isEmpty {
                Spacer()
                Text(waiting == 0 ? "Nothing needs you" : "Open Quark to see them").font(.callout).foregroundStyle(.secondary)
                Spacer()
            } else {
                ForEach(items.prefix(most)) { item in
                    Link(destination: link(item)) {
                        HStack(alignment: .top, spacing: 8) {
                            Image(systemName: item.kind.symbol).foregroundStyle(Tone.needsYou.color)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(item.title).font(.callout).lineLimit(1)
                                Text([item.projectName, item.kind.label, item.sinceDate.map { ago($0, now: now) }]
                                    .compactMap { $0 }.joined(separator: " · "))
                                    .font(.caption).foregroundStyle(.secondary).lineLimit(1)
                            }
                            .privacySensitive()
                        }
                    }
                }
                Spacer(minLength: 0)
            }
            let more = waiting > most && !items.isEmpty ? "and \(waiting - min(most, items.count)) more" : nil
            if more != nil || asOf != nil {
                Text([more, asOf].compactMap { $0 }.joined(separator: " · ")).font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Every Project and how its agents are doing.
public struct ProjectsGlance: View {
    let projects: [Glance.Row]
    let summary: String?
    let most: Int
    let now: Date
    let link: (Glance.Row) -> URL

    /// `summary` stands beside the title.
    public init(_ projects: [Glance.Row], summary: String?, most: Int, now: Date, link: @escaping (Glance.Row) -> URL) {
        self.projects = projects
        self.summary = summary
        self.most = most
        self.now = now
        self.link = link
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                GlanceHeader("Projects")
                Spacer()
                if let summary, !summary.isEmpty {
                    Text(summary).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
            }
            if projects.isEmpty {
                Spacer()
                Text("No projects yet").font(.callout).foregroundStyle(.secondary)
                Spacer()
            } else {
                ForEach(projects.prefix(most)) { p in
                    Link(destination: link(p)) {
                        HStack(spacing: 8) {
                            Circle().fill(p.tone.color).frame(width: 8, height: 8)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(p.name).font(.callout.weight(.medium)).lineLimit(1)
                                Text(p.line ?? p.lastActive.map { "Quiet · \(ago($0, now: now))" } ?? "Quiet")
                                    .font(.caption).foregroundStyle(.secondary).lineLimit(1)
                            }
                            .privacySensitive()
                            Spacer(minLength: 0)
                            if p.attention > 0 {
                                Text("\(p.attention)").font(.caption.weight(.semibold).monospacedDigit())
                                    .foregroundStyle(Tone.needsYou.color)
                            }
                        }
                    }
                }
                Spacer(minLength: 0)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

extension ProjectSummary {
    /// Its row in a widget.
    public var row: Glance.Row {
        Glance.Row(id: id, name: name, tone: tone, line: doing, lastActive: lastActivity, attention: Int(attention))
    }
}
