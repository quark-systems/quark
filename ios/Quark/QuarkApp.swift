import QuarkKit
import SwiftUI
import UIKit.UIGestureRecognizerSubclass

@main
struct QuarkApp: App {
    @UIApplicationDelegateAdaptor private var delegate: AppDelegate
    @State private var model = AppModel.shared
    @Environment(\.scenePhase) private var scene

    var body: some Scene {
        WindowGroup {
            RootView()
                .environment(model)
                .onOpenURL { url in Task { await model.follow(url) } }
                .background(TouchSensor { model.touched() })
                #if DEBUG
                .task { await model.signInForTests() }
                .overlay { if let why = model.testProblem { Text(why) } }
                #endif
        }
        .onChange(of: scene, initial: true) { model.setActive(scene != .background) }
    }
}

struct RootView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        Group {
            if let live = model.live {
                MainView().environment(live).id(live.home.id)
            } else if model.isLoaded {
                NavigationStack { SignInView() }
            } else {
                ProgressView()
            }
        }
        .sheet(isPresented: $model.isPairing) {
            NavigationStack {
                SignInView().toolbar { ToolbarItem(placement: .cancellationAction) { Button("Cancel") { model.isPairing = false } } }
            }
        }
    }
}

/// Notes that the person touched the app, without taking the touch.
private struct TouchSensor: UIViewRepresentable {
    let touched: () -> Void

    final class Recognizer: UIGestureRecognizer {
        var touched: () -> Void = {}
        override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
            touched()
            state = .failed
        }
    }

    final class Sensor: UIView {
        let recognizer = Recognizer()
        override func didMoveToWindow() {
            super.didMoveToWindow()
            recognizer.view?.removeGestureRecognizer(recognizer)
            recognizer.cancelsTouchesInView = false
            window?.addGestureRecognizer(recognizer)
        }
    }

    func makeUIView(context: Context) -> Sensor {
        let v = Sensor()
        v.isUserInteractionEnabled = false
        v.recognizer.touched = touched
        return v
    }

    func updateUIView(_ v: Sensor, context: Context) { v.recognizer.touched = touched }
}
