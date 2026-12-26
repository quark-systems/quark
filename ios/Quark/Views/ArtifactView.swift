import QuarkKit
import SwiftUI
import UIKit

/// One file of a project's library: a document or an image as it reads. A page or a diagram
/// needs the desktop app, which runs it apart from everything else.
struct ArtifactView: View {
    @Environment(LiveQuark.self) private var live
    let slug: String
    let title: String
    let project: String
    @State private var artifact: Artifact?
    @State private var content: Data?
    @State private var problem: String?

    /// Past this it is not something to read on a phone.
    private static let most: Int64 = 5_000_000

    private func isShown(_ a: Artifact) -> Bool {
        a.bytes <= Self.most && (a.kind == "doc" || a.kind == "image" || a.kind == "data" || (a.kind == "file" && a.mime.hasPrefix("text/")))
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 6) {
                    ProjectLabel(id: project)
                    if let a = artifact { Text("· \(Artifact.label(a.kind)) · version \(a.currentVersion)").lineLimit(1) }
                }
                .font(.subheadline).foregroundStyle(.secondary)
                Text(artifact?.title ?? title).font(.title2.bold())
                if let a = artifact {
                    if let content { shown(a, content) } else if !isShown(a) {
                        if let s = a.summary { Prose(text: s) }
                        Label("Open it in Quark on a computer.", systemImage: "desktopcomputer").foregroundStyle(.secondary)
                    }
                }
                if let problem { Text(problem).font(.footnote).foregroundStyle(.red) }
            }
            .padding(16)
            .frame(maxWidth: 720, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .overlay { if problem == nil, artifact.map({ isShown($0) && content == nil }) ?? true { ProgressView() } }
        .navigationTitle("Artifact")
        .navigationBarTitleDisplayMode(.inline)
        .task(id: live.revision("project:\(project)")) { await read() }
    }

    @ViewBuilder private func shown(_ a: Artifact, _ data: Data) -> some View {
        if a.kind == "image" {
            if let image = UIImage(data: data) { Image(uiImage: image).resizable().scaledToFit() } else { Text("This image can't be shown.") }
        } else {
            let text = String(decoding: data, as: UTF8.self)
            if a.kind == "doc" { Prose(text: text) } else {
                ScrollView(.horizontal) { Text(text).font(.system(.footnote, design: .monospaced)).textSelection(.enabled) }
            }
        }
    }

    private func read() async {
        do {
            let client = try await live.client
            let a = try await client.artifact(project: project, slug: slug)
            if content == nil || a.currentVersion != artifact?.currentVersion, isShown(a) {
                content = try await client.artifactContent(project: project, slug: slug, version: a.currentVersion)
            }
            artifact = a
            problem = nil
        } catch { if !Task.isCancelled, content == nil { problem = error.localizedDescription } }
    }
}
