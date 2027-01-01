// swift-tools-version:5.5
import PackageDescription

let package = Package(
  name: "OKayLyricLiveAttributes",
  platforms: [
    .iOS(.v15)
  ],
  products: [
    .library(
      name: "OKayLyricLiveAttributes",
      type: .static,
      targets: ["OKayLyricLiveAttributes"]
    )
  ],
  targets: [
    .target(
      name: "OKayLyricLiveAttributes",
      path: "Sources/OKayLyricLiveAttributes"
    )
  ]
)
