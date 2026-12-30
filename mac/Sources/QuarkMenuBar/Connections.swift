import Combine
import Foundation
import QuarkKit

/// The other connections QuarkBar shows beside this Mac's quarkd: each Quark Cluster and
/// each Quark at another address added in the desktop app or the CLI (the shared connection
/// list and sign-ins, crates/quark-client), with what waits on you there. Read every
/// minute and whenever the list changes.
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
        /// A Quark someone runs themselves, not one on Quark Cloud.
        var isDirect: Bool { connection.isDirect }
    }

    @Published private(set) var summaries: [Summary] = []
    /// Set when the connection list can't be read; cleared when it works
    /// again. While set, no summaries are shown.
    @Published private(set) var listProblem: String?

    private let store: ConnectionStore
    private let cloud: QuarkCloud
    private let signIns: DeviceSignIns
    private var watch: ConnectionWatch?
    private var poll: Task<Void, Never>?

    init(store: ConnectionStore = ConnectionStore()) {
        self.store = store
        let secrets = defaultSecrets(store: store)
        cloud = QuarkCloud(store: store, secrets: secrets)
        signIns = DeviceSignIns(store: store, secrets: secrets)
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

    /// The connections in the shared list, each asked what waits on you: at once, so one out
    /// of reach holds up no other.
    func load() async {
        let listed: [Connection]
        do {
            listed = try store.list()
        } catch {
            listProblem = "The list of connections can't be read."
            summaries = []
            return
        }
        listProblem = nil
        let others = listed.filter { $0.isDirect || ($0.kind == .cloud && $0.control != nil && $0.cluster != nil) }
        let reads = others.map { c in Task { await read(c) } }
        var next: [Summary] = []
        for (c, state) in zip(others, reads) { next.append(Summary(connection: c, state: await state.value)) }
        if next != summaries { summaries = next }
    }

    private func read(_ c: Connection) async -> Summary.State {
        if c.isDirect { return await readDirect(c) }
        guard let control = c.control, let cluster = c.cluster else { return .unreachable("not a Cluster") }
        if c.state?.signedIn == false { return .signedOut }
        do {
            let token = try await cloud.clusterToken(control, cluster: cluster)
            let named = token.address ?? c.address
            guard !named.isEmpty else { return .unreachable("no address yet") }
            guard let base = QuarkAddress.cloudAddress(named) else {
                return .unreachable("Quark Cloud named an address that can't be used.")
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

    private func readDirect(_ c: Connection) async -> Summary.State {
        guard let base = c.url, base.scheme != nil else { return .unreachable("no address") }
        do {
            return .ok(needsYou: try await signIns.client(base).status().withoutHidden().attention.count)
        } catch QuarkError.needsCode, QuarkError.status(401, _) {
            return .signedOut
        } catch {
            return .unreachable(error.localizedDescription)
        }
    }
}
