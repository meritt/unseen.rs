// swift-tools-version: 6.4
import Foundation
import PackageDescription

let release: (url: String, checksum: String)? = (url: "https://github.com/meritt/unseen.rs/releases/download/v0.2.0/unseen-v0.2.0-xcframework.zip", checksum: "d3159ae5d9b2d56a432a4f2e62428bc0ed8b8fe2a24be3c9e45be50945fed265")

let local = "packages/swift/UnseenFFI.xcframework"
let ffi: Target
if FileManager.default.fileExists(atPath: Context.packageDirectory + "/" + local) {
    ffi = .binaryTarget(name: "UnseenFFI", path: local)
} else if let release {
    ffi = .binaryTarget(name: "UnseenFFI", url: release.url, checksum: release.checksum)
} else {
    fatalError("no released UnseenFFI yet: build \(local) with `cargo xtask xcframework`")
}

let package = Package(
    name: "Unseen",
    platforms: [.macOS(.v27)],
    products: [
        .library(name: "Unseen", targets: ["Unseen"]),
    ],
    targets: [
        ffi,
        .target(name: "Unseen", dependencies: ["UnseenFFI"], path: "packages/swift/Sources/Unseen"),
        .testTarget(name: "UnseenTests", dependencies: ["Unseen"], path: "packages/swift/Tests/UnseenTests"),
    ]
)
