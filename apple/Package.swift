// swift-tools-version:5.9
import PackageDescription

// What Quark's Apple apps share: QuarkBar with its widgets (mac/) and the iPhone and
// iPad app (ios/). All are clients of quarkd's HTTP API only (api/openapi.json).
let package = Package(
    name: "QuarkApple",
    platforms: [.macOS(.v14), .iOS("26.0")],
    products: [
        .library(name: "QuarkKit", targets: ["QuarkKit"]),
        .library(name: "QuarkUI", targets: ["QuarkUI"]),
    ],
    targets: [
        // quarkd and Quark Cloud API models and clients. No UI framework.
        .target(name: "QuarkKit"),
        // How Quark's state words look.
        .target(name: "QuarkUI", dependencies: ["QuarkKit"]),
        .testTarget(
            name: "QuarkKitTests",
            dependencies: ["QuarkKit"],
            resources: [.copy("Fixtures")]
        ),
    ]
)
