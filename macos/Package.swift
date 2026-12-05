// swift-tools-version: 6.0

// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

import PackageDescription

let package = Package(
    name: "stscp",
    platforms: [
        .macOS(.v13)
    ],
    products: [
        .executable(name: "stscp", targets: ["stscp"])
    ],
    targets: [
        .executableTarget(
            name: "stscp",
            path: "Sources/stscp"
        ),
        .testTarget(name: "stscpTests", dependencies: ["stscp"])
    ]
)
