import AuthenticationServices
import QuarkKit
import SwiftUI

/// Signs in to a Quark Cloud: the first screen, and "Add connection".
struct SignInView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.webAuthenticationSession) private var browser
    @Environment(\.dismiss) private var dismiss
    @State private var address: String
    @State private var problem: String?
    @State private var isWorking = false
    @FocusState private var isTyping: Bool

    init(address: String = "") { _address = State(initialValue: address) }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 24) {
                VStack(alignment: .leading, spacing: 10) {
                    Image("QuarkMark").resizable().frame(width: 56, height: 56).accessibilityHidden(true)
                    Text("Sign in to Quark Cloud").font(.largeTitle.bold())
                    Text("Your projects, and whatever needs you, on this \(UIDevice.current.model).").foregroundStyle(.secondary)
                }
                VStack(alignment: .leading, spacing: 8) {
                    Text("Quark Cloud address").font(.subheadline.weight(.semibold))
                    TextField("quark.example.com", text: $address)
                        .textFieldStyle(.roundedBorder)
                        .controlSize(.large)
                        .keyboardType(.URL)
                        .textContentType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .submitLabel(.go)
                        .focused($isTyping)
                        .onSubmit(signIn)
                        .accessibilityLabel("Quark Cloud address")
                    Text("The same address you open in a browser.").font(.footnote).foregroundStyle(.secondary)
                }
                if let problem {
                    Label(problem, systemImage: "exclamationmark.triangle").font(.callout).foregroundStyle(.red)
                }
                Button(action: signIn) {
                    HStack {
                        if isWorking { ProgressView() }
                        Text("Continue with GitHub").fontWeight(.semibold)
                    }
                    .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                .disabled(isWorking || address.trimmingCharacters(in: .whitespaces).isEmpty)
                Text("This \(UIDevice.current.model) gets its own sign-in, which you can end from your account. Your agents' sign-ins never come to it.")
                    .font(.footnote).foregroundStyle(.secondary)
            }
            .frame(maxWidth: 480)
            .padding(24)
            .frame(maxWidth: .infinity)
        }
        .scrollDismissesKeyboard(.interactively)
        .defaultScrollAnchor(.center, for: .alignment)
    }

    private func signIn() {
        guard !isWorking else { return }
        isTyping = false
        isWorking = true
        problem = nil
        Task {
            defer { isWorking = false }
            do {
                try await model.signIn(address: address) {
                    try await browser.authenticate(using: $0, callbackURLScheme: CloudSignIn.scheme)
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
