import Combine
import Foundation
import QuarkKit

/// The other connections QuarkBar shows beside this Mac's quarkd: each Quark Cluster
/// signed in from the desktop app (the shared connection list, crates/quark-client),
/// with what waits on you there. Read every minute and whenever the list changes.
@MainActor
final class RemoteConnections: ObservableObject {
    struct Summary: Identifiable, Equatable {
        enum State: Equatable {
            case reading
            case ok(needsYou: Int)
            case signedOut
            case asleep
            case unreachable(String)
        }

        var connection: Connection
        var state: State
        var id: String { connection.id }
    }

    @Published private(set) var summaries: [Summary] = []

    private let store: ConnectionStore
    private let cloud: QuarkCloud
    private var watch: ConnectionWatch?
    private var poll: Task<Void, Never>?

    init(store: ConnectionStore = ConnectionStore()) {
        self.store = store
        cloud = QuarkCloud(store: store, secrets: defaultSecrets(store: store))
    }

    func start() {
        watch = ConnectionStore.watch { [weak self] in
            Task { @MainActor in await self?.load() }
        }
        poll = Task { [weak self] in
            while !Task.isCancelled {
                await self?.load()
                try? await Task.sleep(nanoseconds: 60 * 1_000_000_000)
            }
        }
    }

    /// The Clusters in the shared list, each asked what waits on you.
    func load() async {
        let clusters = ((try? store.list()) ?? []).filter { $0.kind == .cloud && $0.control != nil && $0.cluster != nil }
        var next: [Summary] = []
        for c in clusters {
            next.append(Summary(connection: c, state: await read(c)))
        }
        if next != summaries { summaries = next }
    }

    private func read(_ c: Connection) async -> Summary.State {
        guard let control = c.control, let cluster = c.cluster else { return .unreachable("not a Cluster") }
        if c.state?.signedIn == false { return .signedOut }
        do {
            let token = try await cloud.clusterToken(control, cluster: cluster)
            guard let base = URL(string: token.address ?? c.address), base.scheme != nil else {
                return .unreachable("no address yet")
            }
            let cloud = self.cloud
            let client = QuarkClient(base: base, bearer: { try await cloud.clusterToken(control, cluster: cluster).token })
            let status = try await client.status()
            return .ok(needsYou: status.withoutHidden().attention.count)
        } catch CloudError.signedOut, CloudError.notSignedIn {
            return .signedOut
        } catch QuarkError.asleep, QuarkError.waking, QuarkError.saving {
            return .asleep
        } catch let QuarkError.status(code, _) where code == 503 {
            return .asleep
        } catch {
            return .unreachable(error.localizedDescription)
        }
    }
}
