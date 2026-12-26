import AuthenticationServices
import QuarkKit
import SwiftUI

/// Signs in to a Quark Cloud, or connects to a Quark at its own address: the first screen, and
/// "Add connection".
struct SignInView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.webAuthenticationSession) private var browser
    @Environment(\.dismiss) private var dismiss
    private enum Kind { case cloud, address }

    @State private var kind = Kind.cloud
    @State private var address: String
    @State private var name = ""
    /// Signing in again: to the same Quark Cloud, not to something else.
    private let isAgain: Bool
    @State private var problem: String?
    @State private var isWorking = false
    @FocusState private var isTyping: Bool
    @FocusState private var isNaming: Bool

    init(address: String = "") {
        _address = State(initialValue: address)
        isAgain = !address.isEmpty
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 24) {
                VStack(alignment: .leading, spacing: 10) {
                    Image("QuarkMark").resizable().frame(width: 56, height: 56).accessibilityHidden(true)
                    Text(kind == .cloud ? "Sign in to Quark Cloud" : "Connect to your Quark").font(.largeTitle.bold())
                    Text("Your projects, and whatever needs you, on this \(UIDevice.current.model).").foregroundStyle(.secondary)
                }
                if !isAgain {
                    Picker("Connect to", selection: $kind) {
                        Text("Quark Cloud").tag(Kind.cloud)
                        Text("Another address").tag(Kind.address)
                    }
                    .pickerStyle(.segmented)
                    .disabled(isWorking)
                    .onChange(of: kind) { problem = nil }
                }
                VStack(alignment: .leading, spacing: 8) {
                    Text(kind == .cloud ? "Quark Cloud address" : "Address").font(.subheadline.weight(.semibold))
                    TextField(kind == .cloud ? "quark.example.com" : "machine.tailnet.ts.net", text: $address)
                        .textFieldStyle(.roundedBorder)
                        .controlSize(.large)
                        .keyboardType(.URL)
                        .textContentType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .submitLabel(.go)
                        .focused($isTyping)
                        .onSubmit(go)
                        .accessibilityLabel(kind == .cloud ? "Quark Cloud address" : "Address")
                    Text(kind == .cloud ? "The same address you open in a browser."
                        : "A Quark you run yourself. Use https://, or http:// with a Tailscale machine's full name.")
                        .font(.footnote).foregroundStyle(.secondary)
                }
                if kind == .address {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("Name (optional)").font(.subheadline.weight(.semibold))
                        TextField("Workshop", text: $name)
                            .textFieldStyle(.roundedBorder)
                            .controlSize(.large)
                            .submitLabel(.go)
                            .focused($isNaming)
                            .onSubmit(go)
                            .accessibilityLabel("Name")
                    }
                }
                if let problem {
                    Label(problem, systemImage: "exclamationmark.triangle").font(.callout).foregroundStyle(.red)
                }
                Button(action: go) {
                    HStack {
                        if isWorking { ProgressView() }
                        Text(kind == .cloud ? "Continue with GitHub" : "Connect").fontWeight(.semibold)
                    }
                    .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                .disabled(isWorking || address.trimmingCharacters(in: .whitespaces).isEmpty)
                Text(kind == .cloud
                    ? "This \(UIDevice.current.model) gets its own sign-in, which you can end from your account. Your agents' sign-ins never come to it."
                    : "There is no sign-in: anyone who can reach this address can use that Quark.")
                    .font(.footnote).foregroundStyle(.secondary)
            }
            .frame(maxWidth: 480)
            .padding(24)
            .frame(maxWidth: .infinity)
        }
        .scrollDismissesKeyboard(.interactively)
        .defaultScrollAnchor(.center, for: .alignment)
    }

    private func go() {
        guard !isWorking, !address.trimmingCharacters(in: .whitespaces).isEmpty else { return }
        isTyping = false
        isNaming = false
        isWorking = true
        problem = nil
        Task {
            defer { isWorking = false }
            do {
                if kind == .address {
                    try await model.add(address: address, name: name)
                } else {
                    try await model.signIn(address: address) {
                        try await browser.authenticate(using: $0, callbackURLScheme: CloudSignIn.scheme)
                    }
                }
                dismiss()
            } catch let error as ASWebAuthenticationSessionError where error.code == .canceledLogin {
                // Closed the sheet: nothing to explain.
            } catch {
                problem = error.localizedDescription
            }
        }
    }
}
