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
    @State private var code = ""
    /// The Quark at this address asked for a code, or one came in a link.
    @State private var asksCode: Bool
    /// Signing in again: to the same one, not to something else.
    @State private var isAgain: Bool
    @State private var problem: String?
    @State private var isWorking = false
    @FocusState private var isTyping: Bool
    @FocusState private var isNaming: Bool
    @FocusState private var isCoding: Bool

    init(again home: Home? = nil) {
        _address = State(initialValue: home?.control ?? "")
        _kind = State(initialValue: home?.isDirect == true ? .address : .cloud)
        _name = State(initialValue: home?.label ?? "")
        _asksCode = State(initialValue: home?.isDirect == true)
        _isAgain = State(initialValue: home != nil)
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 24) {
                VStack(alignment: .leading, spacing: 10) {
                    Image("QuarkMark").resizable().frame(width: 56, height: 56).accessibilityHidden(true)
                    Text(kind == .cloud ? "Sign in to Quark Cloud" : isAgain ? "Sign in again" : "Connect to your Quark").font(.largeTitle.bold())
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
                if kind == .address, asksCode { codeField }
                if kind == .address, !isAgain { nameField }
                if let problem {
                    Label(problem, systemImage: "exclamationmark.triangle").font(.callout).foregroundStyle(.red)
                }
                Button(action: go) {
                    HStack {
                        if isWorking { ProgressView() }
                        Text(kind == .cloud ? "Continue with GitHub" : asksCode ? "Sign in" : "Connect").fontWeight(.semibold)
                    }
                    .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                .disabled(!canGo)
                Text(kind == .cloud
                    ? "This \(UIDevice.current.model) gets its own sign-in, which you can end from your account. Your agents' sign-ins never come to it."
                    : "This \(UIDevice.current.model) gets its own sign-in with a code, which you can end from any device signed in to that Quark.")
                    .font(.footnote).foregroundStyle(.secondary)
            }
            .frame(maxWidth: 480)
            .padding(24)
            .frame(maxWidth: .infinity)
        }
        .scrollDismissesKeyboard(.interactively)
        .defaultScrollAnchor(.center, for: .alignment)
        .onAppear { model.forms += 1 }
        .onDisappear { model.forms -= 1 }
        .onChange(of: model.pairLink, initial: true) { _, link in
            guard let link, !isWorking else { return }
            model.pairLink = nil
            // Another Quark than the one to sign in to again.
            if isAgain, link.address != address {
                isAgain = false
                name = ""
            }
            kind = .address
            address = link.address
            code = link.code
            asksCode = true
            problem = nil
        }
        // The code asked for was the last address's.
        .onChange(of: address) { if code.isEmpty { asksCode = isAgain } }
    }

    private var codeField: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Code").font(.subheadline.weight(.semibold))
            TextField("XXXX-XXXX", text: $code)
                .textFieldStyle(.roundedBorder)
                .controlSize(.large)
                .font(.body.monospaced())
                .textContentType(.oneTimeCode)
                .textInputAutocapitalization(.characters)
                .autocorrectionDisabled()
                .submitLabel(.go)
                .focused($isCoding)
                .onSubmit(go)
                .accessibilityLabel("Code")
            Text("Run quarkd pair on the computer this Quark runs on, or open Connections on a device that is signed in and choose Sign in a device. Type the code here, or scan its QR code with the Camera app.")
                .font(.footnote).foregroundStyle(.secondary)
        }
    }

    private var nameField: some View {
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

    private var canGo: Bool {
        !isWorking && !address.trimmingCharacters(in: .whitespaces).isEmpty
            && (kind == .cloud || !asksCode || !code.trimmingCharacters(in: .whitespaces).isEmpty)
    }

    private func go() {
        guard canGo else { return }
        isTyping = false
        isNaming = false
        isCoding = false
        isWorking = true
        problem = nil
        Task {
            defer { isWorking = false }
            do {
                if kind == .address {
                    try await model.add(address: address, name: name, code: asksCode ? code : "")
                } else {
                    try await model.signIn(address: address) {
                        try await browser.authenticate(using: $0, callbackURLScheme: CloudSignIn.scheme)
                    }
                }
                dismiss()
            } catch let error as ASWebAuthenticationSessionError where error.code == .canceledLogin {
                // Closed the sheet: nothing to explain.
            } catch QuarkAddress.Problem.needsCode where !asksCode {
                asksCode = true
                isCoding = true
            } catch {
                problem = error.localizedDescription
            }
        }
    }
}
