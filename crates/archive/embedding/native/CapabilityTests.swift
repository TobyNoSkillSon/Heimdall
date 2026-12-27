// Build with Sources/EmbeddingWorker/EmbeddingCapabilities.swift alone. No MLX or Core ML linkage.
@main
struct CapabilityTests {
    static func main() {
        // Simulated device inventory. A virtual guest can have a different inventory on the same host.
        for chip in ["M1", "M2", "M3", "M4", "M5", "M6", "future Apple Silicon"] {
            precondition(EmbeddingCapabilities.canTryANE(arm64: true, neuralEngine: true), chip)
            precondition(!EmbeddingCapabilities.canTryANE(arm64: true, neuralEngine: false), chip)
        }
        precondition(!EmbeddingCapabilities.canTryANE(arm64: false, neuralEngine: true))
        precondition(EmbeddingCapabilities.passesParity(0.999))
        precondition(!EmbeddingCapabilities.passesParity(0.9989))
        precondition(!EmbeddingCapabilities.passesParity(.nan))
        precondition(!EmbeddingCapabilities.passesParity(.infinity))
        print("19 capability and parity assertions passed")
    }
}
