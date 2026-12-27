// swift-tools-version:5.9
import PackageDescription

// The Quark menubar app and its widgets. Both are clients of quarkd only: every
// fact they show and every action they take goes through quarkd's HTTP API
// (see api/openapi.json). The client itself is the shared package in apple/.
let shared: [Target.Dependency] = [
    .product(name: "QuarkKit", package: "apple"),
    .product(name: "QuarkUI", package: "apple"),
]

let package = Package(
    name: "QuarkMenuBar",
    platforms: [.macOS(.v14)],
    products: [
        .executable(name: "QuarkMenuBar", targets: ["QuarkMenuBar"]),
        .executable(name: "QuarkWidgets", targets: ["QuarkWidgets"]),
    ],
    dependencies: [.package(path: "../apple")],
    targets: [
        .executableTarget(name: "QuarkMenuBar", dependencies: shared),
        // The WidgetKit extension; scripts/package.sh wraps it in an .appex inside QuarkBar.app.
        .executableTarget(name: "QuarkWidgets", dependencies: shared),
    ]
)
