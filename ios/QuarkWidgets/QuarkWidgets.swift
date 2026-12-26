import QuarkKit
import QuarkUI
import SwiftUI
import WidgetKit

// Home Screen and Lock Screen widgets. They show what the app last read (Glance in QuarkKit),
// and say from when that is once it is an hour old.

@main
struct QuarkWidgets: WidgetBundle {
    var body: some Widget {
        NeedsYouWidget()
        ProjectsWidget()
    }
}

struct Entry: TimelineEntry {
    var date: Date
    /// Nil until the app has read a Quark.
    var glance: Glance?

    var asOf: String? {
        guard let glance, date.timeIntervalSince(glance.readAt) >= 3600 else { return nil }
        return "As of \(ago(glance.readAt, now: date))"
    }
}

struct Provider: TimelineProvider {
    func placeholder(in context: Context) -> Entry { Entry(date: Date(), glance: Glance(readAt: Date(), items: [], projects: [])) }

    func getSnapshot(in context: Context, completion: @escaping (Entry) -> Void) {
        completion(Entry(date: Date(), glance: Glance.saved()))
    }

    /// The same content with its ages moving on. The app reloads it when there is news.
    func getTimeline(in context: Context, completion: @escaping (Timeline<Entry>) -> Void) {
        let now = Date(), glance = Glance.saved()
        let entries = [0, 15, 30, 60, 120, 240, 480].map { Entry(date: now.addingTimeInterval($0 * 60), glance: glance) }
        completion(Timeline(entries: entries, policy: .atEnd))
    }
}

struct NeedsYouWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: "systems.quark.ios.needs-you", provider: Provider()) { entry in
            NeedsYouView(entry: entry).containerBackground(.background, for: .widget)
        }
        .configurationDisplayName("Needs you")
        .description("Decisions, red PRs and stuck workers waiting on you.")
        .supportedFamilies([.systemSmall, .systemMedium, .systemLarge, .accessoryCircular, .accessoryRectangular, .accessoryInline])
    }
}

struct NeedsYouView: View {
    let entry: Entry
    @Environment(\.widgetFamily) private var family

    var body: some View {
        if let g = entry.glance {
            switch family {
            case .systemMedium, .systemLarge:
                NeedsYouList(g.items, waiting: g.waiting, most: family == .systemLarge ? 7 : 3, now: entry.date, asOf: entry.asOf) { Glance.link($0) }
            case .accessoryCircular:
                ZStack {
                    AccessoryWidgetBackground()
                    VStack(spacing: 0) {
                        Image(systemName: "tray.full").font(.caption)
                        Text("\(g.waiting)").font(.title2.weight(.semibold).monospacedDigit())
                    }
                }
                .accessibilityElement()
                .accessibilityLabel(words(g))
                .widgetURL(first(g))
            case .accessoryRectangular:
                VStack(alignment: .leading, spacing: 1) {
                    Text(words(g)).font(.headline).lineLimit(1).widgetAccentable()
                    if let item = g.items.first {
                        Text(item.title).font(.caption).lineLimit(2).privacySensitive()
                    } else if let asOf = entry.asOf {
                        Text(asOf).font(.caption).lineLimit(1)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .widgetURL(first(g))
            case .accessoryInline:
                Label(words(g), systemImage: "tray.full").widgetURL(first(g))
            default:
                NeedsYouCount(waiting: g.waiting, first: g.items.first, asOf: entry.asOf).widgetURL(first(g))
            }
        } else {
            Unread(isShort: family == .accessoryCircular)
        }
    }

    private func words(_ g: Glance) -> String { g.waiting == 0 ? "Nothing needs you" : g.waiting == 1 ? "1 needs you" : "\(g.waiting) need you" }

    private func first(_ g: Glance) -> URL? { g.items.first.map { Glance.link($0) } }
}

struct ProjectsWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: "systems.quark.ios.projects", provider: Provider()) { entry in
            ProjectsView(entry: entry).containerBackground(.background, for: .widget)
        }
        .configurationDisplayName("Projects")
        .description("Every project and how its agents are doing.")
        .supportedFamilies([.systemMedium, .systemLarge])
    }
}

struct ProjectsView: View {
    let entry: Entry
    @Environment(\.widgetFamily) private var family

    var body: some View {
        if let g = entry.glance {
            ProjectsGlance(g.projects, summary: entry.asOf, most: family == .systemLarge ? 8 : 3, now: entry.date) { Glance.link($0) }
        } else {
            Unread(isShort: false)
        }
    }
}

/// Before the app has read a Quark, or once it is signed out.
private struct Unread: View {
    let isShort: Bool

    var body: some View {
        if isShort {
            Image(systemName: "tray.full").accessibilityLabel("Open Quark")
        } else {
            Text("Open Quark to see your projects here").font(.callout).foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}
