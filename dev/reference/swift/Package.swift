// swift-tools-version:6.0
// Checks tergi's Swift tokens against the parser of swift-syntax, which
// the Swift compiler uses too. See main.swift.

import PackageDescription

let package = Package(
    name: "swift-check",
    dependencies: [
        .package(url: "https://github.com/swiftlang/swift-syntax", exact: "604.0.0")
    ],
    targets: [
        .executableTarget(
            name: "swift-check",
            dependencies: [
                .product(name: "SwiftParser", package: "swift-syntax"),
                .product(name: "SwiftSyntax", package: "swift-syntax"),
            ]
        )
    ]
)
