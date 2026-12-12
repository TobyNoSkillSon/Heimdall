// swift-tools-version: 6.2
import PackageDescription
let package = Package(
    name: "HeimdallEmbedding", platforms: [.macOS(.v14)],
    products: [.executable(name: "heimdall-embedding-worker", targets: ["EmbeddingWorker"])],
    dependencies: [
        // MLX Swift LM c53d7d48 with mlx-swift-lm-0.33.patch (MLX Swift 0.33.0's Sendable compile API, Swift 5 mode):
        // scripts/build_embedding_native.py fetches that revision into vendor/ and applies the patch before resolving.
        .package(path: "vendor/mlx-swift-lm", traits: []),
        .package(url: "https://github.com/ml-explore/mlx-swift", exact: "0.33.0"),
        .package(url: "https://github.com/huggingface/swift-transformers.git", revision: "150169bfba0889c229a2ce7494cf8949f18e6906")
    ],
    targets: [.executableTarget(name: "EmbeddingWorker", dependencies: [
        .product(name: "MLXLMCommon", package: "mlx-swift-lm"),
        .product(name: "MLX", package: "mlx-swift"), .product(name: "MLXNN", package: "mlx-swift"),
        .product(name: "MLXFFT", package: "mlx-swift"), .product(name: "Tokenizers", package: "swift-transformers")
    ])], swiftLanguageModes: [.v5])
