/// Hardware names and GPU generations are deliberately absent. A VM may expose Metal alone.
enum EmbeddingCapabilities {
    #if arch(arm64)
    static let arm64 = true
    #else
    static let arm64 = false
    #endif

    static func canTryANE(arm64: Bool, neuralEngine: Bool) -> Bool {
        arm64 && neuralEngine
    }

    static func passesParity(_ cosine: Double, media: Bool = false) -> Bool {
        cosine.isFinite && cosine >= (media ? 0.990 : 0.999)
    }
}
