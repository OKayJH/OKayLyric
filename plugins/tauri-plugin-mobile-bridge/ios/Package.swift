// swift-tools-version:5.5
import PackageDescription

let package = Package(
  name: "tauri-plugin-mobile-bridge",
  platforms: [
    .iOS(.v15)
  ],
  products: [
    .library(
      name: "tauri-plugin-mobile-bridge",
      type: .static,
      targets: ["tauri-plugin-mobile-bridge"]
    )
  ],
  dependencies: [
    .package(name: "Tauri", path: "../.tauri/tauri-api"),
    .package(name: "OKayLyricLiveAttributes", path: "../ios-live-attributes")
  ],
  targets: [
    .target(
      name: "tauri-plugin-mobile-bridge",
      dependencies: [
        .byName(name: "Tauri"),
        .product(name: "OKayLyricLiveAttributes", package: "OKayLyricLiveAttributes")
      ],
      path: "Sources"
    )
  ]
)
