// Apple Neural Engine (Core ML FP16, CPU_AND_NE) backend for EmbeddingGemma 2 battery mode.
// Runs the exact same model weights on the ANE (trunk + optional 960x624 vision + optional 20s audio)
// with zero GPU dispatches for text, standard MacBook screens, and <=20s audio chunks. Anything outside
// fixed ANE geometry falls back transparently to the MLX BF16 GPU path in Worker.swift.
import Foundation
import CoreML
import Accelerate
import Darwin

/// Zero-GPU memory-mapped reader for `language_model.embed_tokens.weight` (BF16 [vocab, 512]) in model.safetensors.
final class SafeTensorsEmbedTable {
    let mapped: Data
    let byteOffset: Int
    let vocabSize: Int
    let hiddenSize: Int
    let embScale: Float

    init(weightsDirectory: URL, hiddenSize: Int = 512) throws {
        let url = weightsDirectory.appendingPathComponent("model.safetensors")
        let source = try FileHandle(forReadingFrom: url)
        defer { try? source.close() }
        guard let length = Int(exactly: try source.seekToEnd()), length >= 8 else {
            throw WorkerError.invalid("safetensors header truncated")
        }
        try source.seek(toOffset: 0)
        guard let prefix = try source.read(upToCount: 8), prefix.count == 8,
              let hLen = Int(exactly: prefix.withUnsafeBytes({ $0.loadUnaligned(as: UInt64.self) })),
              hLen > 0, hLen <= min(length - 8, 16 << 20),
              let headerData = try source.read(upToCount: hLen), headerData.count == hLen else {
            throw WorkerError.invalid("invalid safetensors header length")
        }
        guard let root = try JSONSerialization.jsonObject(with: headerData) as? [String: Any],
              let meta = root["language_model.embed_tokens.weight"] as? [String: Any],
              let dtype = meta["dtype"] as? String, dtype == "BF16",
              let shape = meta["shape"] as? [Int], shape.count == 2, shape[1] == hiddenSize,
              let offsets = meta["data_offsets"] as? [Int], offsets.count == 2,
              offsets[0] >= 0, offsets[1] >= offsets[0], offsets[1] <= length - 8 - hLen,
              (hLen + offsets[0]).isMultiple(of: 2), shape[0] > 0, shape[0] <= length / (hiddenSize * 2),
              offsets[1] - offsets[0] == shape[0] * hiddenSize * 2,
              8 + hLen + offsets[1] <= length else {
            throw WorkerError.invalid("embed_tokens BF16 entry missing in model.safetensors")
        }
        // Map only the token table. The OS faults in the pages used by this prompt.
        let start = 8 + hLen + offsets[0]
        let delta = start % Int(getpagesize())
        let size = delta + offsets[1] - offsets[0]
        guard let ptr = mmap(nil, size, PROT_READ, MAP_PRIVATE, source.fileDescriptor, off_t(start - delta)),
              ptr != MAP_FAILED else { throw WorkerError.invalid("token table mapping failed") }
        self.mapped = Data(bytesNoCopy: ptr, count: size, deallocator: .unmap)
        self.byteOffset = delta
        self.vocabSize = shape[0]
        self.hiddenSize = hiddenSize
        self.embScale = sqrt(Float(hiddenSize))
    }

    /// Write scaled FP16 token embeddings for `ids` into a `[B, 512, 1, L]` Float16 `MLMultiArray` at batch index `row`.
    func fillRow(
        ids: [Int],
        row: Int,
        embPtr: UnsafeMutablePointer<Float16>,
        embStrides: [Int],
        maskPtr: UnsafeMutablePointer<Float16>,
        maskStrides: [Int],
        seqLen: Int
    ) {
        let bStride = embStrides[0]
        let cStride = embStrides[1]
        let lStride = embStrides[3]
        let mbStride = maskStrides[0]
        let mlStride = maskStrides[3]
        let scale = embScale
        let hidden = hiddenSize

        // Zero entire row's mask and embedding buffer first so padded positions stay cleanly 0.
        let rowBase = embPtr.advanced(by: row * bStride)
        let maskBase = maskPtr.advanced(by: row * mbStride)
        for c in 0..<hidden {
            let cBase = rowBase.advanced(by: c * cStride)
            for l in 0..<seqLen { cBase[l * lStride] = 0 }
        }
        for l in 0..<seqLen { maskBase[l * mlStride] = 0 }

        mapped.withUnsafeBytes { raw in
            guard let basePtr = raw.baseAddress?.advanced(by: byteOffset).assumingMemoryBound(to: UInt16.self) else { return }
            let count = min(ids.count, seqLen)
            for l in 0..<count {
                let id = ids[l]
                maskBase[l * mlStride] = 1
                guard id >= 0 && id < vocabSize else { continue }
                let src = basePtr.advanced(by: id * hidden)
                let colOff = l * lStride
                for c in 0..<hidden {
                    let bits = UInt32(UInt16(littleEndian: src[c])) << 16
                    rowBase[c * cStride + colOff] = Float16(Float(bitPattern: bits) * scale)
                }
            }
        }
    }
}

/// CPU-only (Accelerate vDSP + BLAS) log-mel spectrogram matching `Media.swift` bit-for-bit without touching Metal GPU.
final class CPUMelExtractor {
    let window: [Float]
    let filters: [Float] // [257, 128] row-major
    let fftSetup: FFTSetup

    init() throws {
        window = (0..<320).map { Float(0.5 - 0.5 * cos(2.0 * Double.pi * Double($0) / 320.0)) }
        func mel(_ f: Double) -> Double { 2595.0 * log10(1.0 + f / 700.0) }
        let edges = (0..<130).map { 700.0 * (pow(10.0, Double($0) * mel(8000.0) / 129.0 / 2595.0) - 1.0) }
        var vals = [Float](repeating: 0, count: 257 * 128)
        for bin in 0..<257 {
            let hz = Double(bin) * 8000.0 / 256.0
            for m in 0..<128 {
                vals[bin * 128 + m] = Float(max(0.0, min(
                    (hz - edges[m]) / (edges[m + 1] - edges[m]),
                    (edges[m + 2] - hz) / (edges[m + 2] - edges[m + 1])
                )))
            }
        }
        filters = vals
        guard let setup = vDSP_create_fftsetup(9, FFTRadix(kFFTRadix2)) else { throw WorkerError.invalid("FFT setup unavailable") }
        fftSetup = setup
    }

    deinit {
        vDSP_destroy_fftsetup(fftSetup)
    }

    /// Returns flattened `[frames, 128]` float32 log-mel and frame count `frames`.
    func extract(_ samples: [Float]) -> ([Float], Int) {
        let count = max(0, (samples.count + 160 - 321) / 160 + 1)
        guard count > 0 else { return ([], 0) }
        var padded = [Float](repeating: 0, count: 160 + samples.count)
        samples.withUnsafeBufferPointer { src in
            padded.withUnsafeMutableBufferPointer { dst in
                if let s = src.baseAddress, let d = dst.baseAddress {
                    d.advanced(by: 160).update(from: s, count: samples.count)
                }
            }
        }
        var mags = [Float](repeating: 0, count: count * 257)
        var frameBuf = [Float](repeating: 0, count: 512)
        var realp = [Float](repeating: 0, count: 256)
        var imagp = [Float](repeating: 0, count: 256)

        realp.withUnsafeMutableBufferPointer { rBuf in
            imagp.withUnsafeMutableBufferPointer { iBuf in
                var split = DSPSplitComplex(realp: rBuf.baseAddress!, imagp: iBuf.baseAddress!)
                for f in 0..<count {
                    let off = f * 160
                    for j in 0..<320 { frameBuf[j] = padded[off + j] * window[j] }
                    for j in 320..<512 { frameBuf[j] = 0 }
                    frameBuf.withUnsafeBufferPointer { fb in
                        fb.baseAddress!.withMemoryRebound(to: DSPComplex.self, capacity: 256) { cptr in
                            vDSP_ctoz(cptr, 2, &split, 1, 256)
                        }
                    }
                    vDSP_fft_zrip(fftSetup, &split, 1, 9, FFTDirection(FFT_FORWARD))
                    // vDSP_fft_zrip packs DC in realp[0], Nyquist in imagp[0], and scales by 2.
                    let mOff = f * 257
                    mags[mOff] = abs(rBuf[0] * 0.5)
                    mags[mOff + 256] = abs(iBuf[0] * 0.5)
                    for k in 1..<256 {
                        let re = rBuf[k] * 0.5
                        let im = iBuf[k] * 0.5
                        mags[mOff + k] = sqrt(re * re + im * im)
                    }
                }
            }
        }

        // [count, 257] @ [257, 128] -> [count, 128]
        var melOut = [Float](repeating: 0, count: count * 128)
        mags.withUnsafeBufferPointer { a in
            filters.withUnsafeBufferPointer { b in
                melOut.withUnsafeMutableBufferPointer { c in
                    cblas_sgemm(
                        CblasRowMajor, CblasNoTrans, CblasNoTrans,
                        Int32(count), 128, 257,
                        1.0, a.baseAddress!, 257,
                        b.baseAddress!, 128,
                        0.0, c.baseAddress!, 128
                    )
                }
            }
        }
        for i in 0..<melOut.count {
            melOut[i] = log(melOut[i] + 0.001)
        }
        return (melOut, count)
    }
}

/// Core ML Apple Neural Engine backend (macOS 15+ multifunction weight-shared text trunk + optional vision/audio).
/// A fresh installation checks every serving route. Warm loads open individual models on demand.
@available(macOS 15.0, *)
final class ANEBackend {
    struct BucketSpec {
        let seqLen: Int
        let batchSize: Int
        let name: String
    }
    struct Bucket {
        let seqLen: Int
        let batchSize: Int
        let name: String
        let model: MLModel
        let embArray: MLMultiArray
        let maskArray: MLMultiArray
        let embStrides: [Int]
        let maskStrides: [Int]
    }

    static let textSpecs: [BucketSpec] = [
        BucketSpec(seqLen: 32, batchSize: 16, name: "b16_l32"),
        BucketSpec(seqLen: 64, batchSize: 8, name: "b8_l64"),
        BucketSpec(seqLen: 128, batchSize: 8, name: "b8_l128"),
        BucketSpec(seqLen: 256, batchSize: 4, name: "b4_l256"),
        BucketSpec(seqLen: 512, batchSize: 2, name: "b2_l512"),
    ]
    static let screenSpec = BucketSpec(seqLen: 320, batchSize: 1, name: "b1_l320")
    static let audioSpec = BucketSpec(seqLen: 640, batchSize: 1, name: "b1_l640")

    let directory: URL
    let trunkURL: URL
    let visionURL: URL?
    let audioURL: URL?
    let embedTable: SafeTensorsEmbedTable
    let melExtractor: CPUMelExtractor
    private var loadedBuckets: [String: Bucket] = [:]
    private var failedBuckets: Set<String> = []
    private var _visionModel: MLModel? = nil
    private var _visionInput: MLMultiArray? = nil
    private var visionAttempted = false
    private var _audioModel: MLModel? = nil
    private var _audioInput: MLMultiArray? = nil
    private var audioAttempted = false
    var hasVisionAsset: Bool { visionURL != nil }
    var hasAudioAsset: Bool { audioURL != nil }

    /// Loads ANE backend metadata if `trunk_multifunc_fp16.mlmodelc` is present; models compile lazily per bucket.
    static func loadIfAvailable(weightsDirectory: URL) -> ANEBackend? {
        guard ANEConversion.prepare(weightsDirectory: weightsDirectory) else { return nil }
        let dir = ANEConversion.directory(weightsDirectory)
        let trunkURL = dir.appendingPathComponent("trunk_multifunc_fp16.mlmodelc")
        guard FileManager.default.fileExists(atPath: trunkURL.path) else { return nil }
        do {
            return try ANEBackend(directory: dir, weightsDirectory: weightsDirectory, trunkURL: trunkURL)
        } catch {
            fputs("ANE backend load failed (falling back to GPU): \(error.localizedDescription)\n", stderr)
            return nil
        }
    }

    private static func loadBucket(url: URL, spec: BucketSpec) throws -> Bucket {
        let cfg = MLModelConfiguration()
        cfg.computeUnits = .cpuAndNeuralEngine
        cfg.functionName = spec.name
        let model = try MLModel(contentsOf: url, configuration: cfg)
        let emb = try MLMultiArray(shape: [NSNumber(value: spec.batchSize), 512, 1, NSNumber(value: spec.seqLen)], dataType: .float16)
        let mask = try MLMultiArray(shape: [NSNumber(value: spec.batchSize), 1, 1, NSNumber(value: spec.seqLen)], dataType: .float16)
        return Bucket(
            seqLen: spec.seqLen,
            batchSize: spec.batchSize,
            name: spec.name,
            model: model,
            embArray: emb,
            maskArray: mask,
            embStrides: emb.strides.map(\.intValue),
            maskStrides: mask.strides.map(\.intValue)
        )
    }

    private init(directory: URL, weightsDirectory: URL, trunkURL: URL) throws {
        self.melExtractor = try CPUMelExtractor()
        self.directory = directory
        self.trunkURL = trunkURL
        self.embedTable = try SafeTensorsEmbedTable(weightsDirectory: weightsDirectory)
        let vis = directory.appendingPathComponent("vision_960x624_chunked_fp16.mlmodelc")
        self.visionURL = FileManager.default.fileExists(atPath: vis.path) ? vis : nil
        let aud = directory.appendingPathComponent("audio_f2000_fp16.mlmodelc")
        self.audioURL = FileManager.default.fileExists(atPath: aud.path) ? aud : nil
    }

    private func getBucket(_ spec: BucketSpec) -> Bucket? {
        if let cached = loadedBuckets[spec.name] { return cached }
        if failedBuckets.contains(spec.name) { return nil }
        do {
            let b = try Self.loadBucket(url: trunkURL, spec: spec)
            loadedBuckets[spec.name] = b
            return b
        } catch {
            failedBuckets.insert(spec.name)
            fputs("ANE bucket \(spec.name) load failed: \(error.localizedDescription)\n", stderr)
            return nil
        }
    }

    private func getVision() -> (MLModel, MLMultiArray)? {
        if let m = _visionModel, let inp = _visionInput { return (m, inp) }
        if visionAttempted { return nil }
        visionAttempted = true
        guard let url = visionURL else { return nil }
        let cfg = MLModelConfiguration()
        cfg.computeUnits = .cpuAndNeuralEngine
        guard let m = try? MLModel(contentsOf: url, configuration: cfg),
              let inp = try? MLMultiArray(shape: [1, 3, 624, 960], dataType: .float16) else { return nil }
        _visionModel = m; _visionInput = inp
        return (m, inp)
    }

    private func getAudio() -> (MLModel, MLMultiArray)? {
        if let m = _audioModel, let inp = _audioInput { return (m, inp) }
        if audioAttempted { return nil }
        audioAttempted = true
        guard let url = audioURL else { return nil }
        let cfg = MLModelConfiguration()
        cfg.computeUnits = .cpuAndNeuralEngine
        guard let m = try? MLModel(contentsOf: url, configuration: cfg),
              let inp = try? MLMultiArray(shape: [1, 1, 2000, 128], dataType: .float16) else { return nil }
        _audioModel = m; _audioInput = inp
        return (m, inp)
    }

    private func specFor(length: Int) -> BucketSpec? {
        // Single-item / fallback lookup: <=64 goes straight to b8_l64 (the live sweet spot, already loaded at parity
        // self-test); >64 routes cleanly to the next fixed bucket without splitting across token boundaries.
        if length <= 64 { return Self.textSpecs[1] } // b8_l64
        for s in Self.textSpecs.dropFirst(2) where length <= s.seqLen { return s }
        if length <= Self.audioSpec.seqLen { return Self.audioSpec }
        return nil
    }

    private func bucketFor(length: Int) -> Bucket? {
        guard let spec = specFor(length: length) else { return nil }
        return getBucket(spec)
    }

    private func runBucket(_ bucket: Bucket, validRows: Int) throws -> [[Float]] {
        let provider = try MLDictionaryFeatureProvider(dictionary: [
            "inputs_embeds": MLFeatureValue(multiArray: bucket.embArray),
            "valid_mask": MLFeatureValue(multiArray: bucket.maskArray),
        ])
        let out = try bucket.model.prediction(from: provider)
        guard let arr = out.featureValue(for: "embedding")?.multiArrayValue else {
            throw WorkerError.invalid("ANE trunk missing embedding output")
        }
        guard arr.shape.map(\.intValue) == [bucket.batchSize, 768], validRows <= bucket.batchSize,
              arr.dataType == .float16 || arr.dataType == .float32 else {
            throw WorkerError.invalid("invalid ANE trunk output geometry")
        }
        let strides = arr.strides.map(\.intValue)
        let rowStride = strides[0]
        let colStride = strides[1]
        var vectors: [[Float]] = []
        vectors.reserveCapacity(validRows)

        if arr.dataType == .float16 {
            let ptr = arr.dataPointer.assumingMemoryBound(to: Float16.self)
            for r in 0..<validRows {
                var v = [Float](repeating: 0, count: 768)
                var sq: Double = 0
                let base = r * rowStride
                for c in 0..<768 {
                    let f = Float(ptr[base + c * colStride])
                    v[c] = f
                    sq += Double(f) * Double(f)
                }
                let norm = sqrt(sq)
                guard norm.isFinite, norm > 0 else { throw WorkerError.invalid("nonfinite or zero embedding") }
                let inv = Float(1.0 / norm)
                for c in 0..<768 { v[c] *= inv }
                vectors.append(v)
            }
        } else {
            let ptr = arr.dataPointer.assumingMemoryBound(to: Float.self)
            for r in 0..<validRows {
                var v = [Float](repeating: 0, count: 768)
                var sq: Double = 0
                let base = r * rowStride
                for c in 0..<768 {
                    let f = ptr[base + c * colStride]
                    v[c] = f
                    sq += Double(f) * Double(f)
                }
                let norm = sqrt(sq)
                guard norm.isFinite, norm > 0 else { throw WorkerError.invalid("nonfinite or zero embedding") }
                let inv = Float(1.0 / norm)
                for c in 0..<768 { v[c] *= inv }
                vectors.append(v)
            }
        }
        return vectors
    }

    /// Embed one pure-text token sequence on ANE; returns nil if longer than max ANE bucket (640).
    func embedText(_ ids: [Int]) throws -> [Float]? {
        guard let bucket = bucketFor(length: ids.count) else { return nil }
        let embPtr = bucket.embArray.dataPointer.assumingMemoryBound(to: Float16.self)
        let maskPtr = bucket.maskArray.dataPointer.assumingMemoryBound(to: Float16.self)
        embedTable.fillRow(
            ids: ids, row: 0,
            embPtr: embPtr, embStrides: bucket.embStrides,
            maskPtr: maskPtr, maskStrides: bucket.maskStrides,
            seqLen: bucket.seqLen
        )
        // Zero unused batch slots' masks (safe even if stale embeddings sit in slots 1..<B).
        let mbStride = bucket.maskStrides[0]
        let mlStride = bucket.maskStrides[3]
        for r in 1..<bucket.batchSize {
            let mBase = maskPtr.advanced(by: r * mbStride)
            for l in 0..<bucket.seqLen { mBase[l * mlStride] = 0 }
        }
        return try runBucket(bucket, validRows: 1)[0]
    }

    /// Use the same bucket selection as the single-item parity probe.
    func embedTextBatch(_ idLists: [[Int]]) throws -> [[Float]?] {
        var results = [[Float]?](repeating: nil, count: idLists.count)
        var byBucket: [String: (Bucket, [(Int, [Int])])] = [:]
        for (idx, ids) in idLists.enumerated() {
            guard let bucket = bucketFor(length: ids.count) else { continue }
            byBucket[bucket.name, default: (bucket, [])].1.append((idx, ids))
        }
        for (_, (bucket, items)) in byBucket {
            let embPtr = bucket.embArray.dataPointer.assumingMemoryBound(to: Float16.self)
            let maskPtr = bucket.maskArray.dataPointer.assumingMemoryBound(to: Float16.self)
            let mbStride = bucket.maskStrides[0]
            let mlStride = bucket.maskStrides[3]
            for start in stride(from: 0, to: items.count, by: bucket.batchSize) {
                let end = min(start + bucket.batchSize, items.count)
                let slice = items[start..<end]
                for (row, (_, ids)) in slice.enumerated() {
                    embedTable.fillRow(
                        ids: ids, row: row,
                        embPtr: embPtr, embStrides: bucket.embStrides,
                        maskPtr: maskPtr, maskStrides: bucket.maskStrides,
                        seqLen: bucket.seqLen
                    )
                }
                for row in slice.count..<bucket.batchSize {
                    let mBase = maskPtr.advanced(by: row * mbStride)
                    for l in 0..<bucket.seqLen { mBase[l * mlStride] = 0 }
                }
                let vecs = try runBucket(bucket, validRows: slice.count)
                for ((origIdx, _), vec) in zip(slice, vecs) {
                    results[origIdx] = vec
                }
            }
        }
        return results
    }

    /// Embed a single 960x624 screen (plus optional text around it) completely on ANE.
    func embedScreen960x624(pixels: [Float], ids: [Int], softOffset: Int) throws -> [Float]? {
        guard let (vm, vIn) = getVision(), let trunk = getBucket(Self.screenSpec) else { return nil }
        guard pixels.count == 3 * 624 * 960, ids.count <= trunk.seqLen, softOffset >= 0, softOffset <= ids.count - 260 else { return nil }

        let vPtr = vIn.dataPointer.assumingMemoryBound(to: Float16.self)
        let vStrides = vIn.strides.map(\.intValue)
        let vcStride = vStrides[1], vhStride = vStrides[2], vwStride = vStrides[3]
        let plane = 624 * 960
        for c in 0..<3 {
            let srcPlane = c * plane
            let dstPlane = c * vcStride
            for y in 0..<624 {
                let srcRow = srcPlane + y * 960
                let dstRow = dstPlane + y * vhStride
                for x in 0..<960 {
                    vPtr[dstRow + x * vwStride] = Float16(pixels[srcRow + x])
                }
            }
        }
        let vProv = try MLDictionaryFeatureProvider(dictionary: ["pixel_values": MLFeatureValue(multiArray: vIn)])
        let vOut = try vm.prediction(from: vProv)
        guard let softArr = vOut.featureValue(for: "soft_tokens")?.multiArrayValue else {
            throw WorkerError.invalid("ANE vision missing soft_tokens")
        }

        let embPtr = trunk.embArray.dataPointer.assumingMemoryBound(to: Float16.self)
        let maskPtr = trunk.maskArray.dataPointer.assumingMemoryBound(to: Float16.self)
        embedTable.fillRow(
            ids: ids, row: 0,
            embPtr: embPtr, embStrides: trunk.embStrides,
            maskPtr: maskPtr, maskStrides: trunk.maskStrides,
            seqLen: trunk.seqLen
        )
        try spliceSoftTokens(softArr: softArr, count: 260, into: embPtr, embStrides: trunk.embStrides, offset: softOffset)
        return try runBucket(trunk, validRows: 1)[0]
    }

    /// Encode one audio clip (<=2000 mel frames, <=20s) on ANE and return its `[512, nTok]` soft tokens.
    func encodeAudioPart(_ samples: [Float]) throws -> (soft: MLMultiArray, nTok: Int)? {
        guard let (am, aIn) = getAudio() else { return nil }
        let (mel, frames) = melExtractor.extract(samples)
        guard frames > 0, frames <= 2000 else { return nil }
        let nTok = ((frames + 1) / 2 + 1) / 2

        let aPtr = aIn.dataPointer.assumingMemoryBound(to: Float16.self)
        let aStrides = aIn.strides.map(\.intValue)
        let afStride = aStrides[2], amStride = aStrides[3]
        for t in 0..<frames {
            let sOff = t * 128
            let dOff = t * afStride
            for m in 0..<128 { aPtr[dOff + m * amStride] = Float16(mel[sOff + m]) }
        }
        for t in frames..<2000 {
            let dOff = t * afStride
            for m in 0..<128 { aPtr[dOff + m * amStride] = 0 }
        }
        let aProv = try MLDictionaryFeatureProvider(dictionary: ["mel": MLFeatureValue(multiArray: aIn)])
        let aOut = try am.prediction(from: aProv)
        guard let softArr = aOut.featureValue(for: "soft_tokens")?.multiArrayValue else {
            throw WorkerError.invalid("ANE audio missing soft_tokens")
        }
        return (softArr, nTok)
    }

    /// Run audio trunk `b1_l640` with one or more pre-encoded ANE audio soft-token spans spliced into `ids`.
    func embedAudioSpliced(ids: [Int], spans: [(offset: Int, count: Int, soft: MLMultiArray)]) throws -> [Float]? {
        guard let trunk = getBucket(Self.audioSpec), ids.count <= trunk.seqLen else { return nil }
        let embPtr = trunk.embArray.dataPointer.assumingMemoryBound(to: Float16.self)
        let maskPtr = trunk.maskArray.dataPointer.assumingMemoryBound(to: Float16.self)
        embedTable.fillRow(
            ids: ids, row: 0,
            embPtr: embPtr, embStrides: trunk.embStrides,
            maskPtr: maskPtr, maskStrides: trunk.maskStrides,
            seqLen: trunk.seqLen
        )
        for span in spans {
            guard span.offset >= 0, span.count >= 0, span.offset <= ids.count - span.count else { return nil }
            try spliceSoftTokens(softArr: span.soft, count: span.count, into: embPtr, embStrides: trunk.embStrides, offset: span.offset)
        }
        return try runBucket(trunk, validRows: 1)[0]
    }

    private func spliceSoftTokens(
        softArr: MLMultiArray,
        count: Int,
        into embPtr: UnsafeMutablePointer<Float16>,
        embStrides: [Int],
        offset: Int
    ) throws {
        let shape = softArr.shape.map(\.intValue)
        guard shape.count == 4, Array(shape.prefix(3)) == [1, 512, 1], shape[3] >= count,
              softArr.dataType == .float16 || softArr.dataType == .float32 else {
            throw WorkerError.invalid("invalid ANE soft token geometry")
        }
        let scStride = softArr.strides[1].intValue
        let slStride = softArr.strides[3].intValue
        let ecStride = embStrides[1]
        let elStride = embStrides[3]
        if softArr.dataType == .float16 {
            let sPtr = softArr.dataPointer.assumingMemoryBound(to: Float16.self)
            for c in 0..<512 {
                let sBase = c * scStride
                let eBase = c * ecStride
                for l in 0..<count {
                    embPtr[eBase + (offset + l) * elStride] = sPtr[sBase + l * slStride]
                }
            }
        } else {
            let sPtr = softArr.dataPointer.assumingMemoryBound(to: Float.self)
            for c in 0..<512 {
                let sBase = c * scStride
                let eBase = c * ecStride
                for l in 0..<count {
                    embPtr[eBase + (offset + l) * elStride] = Float16(sPtr[sBase + l * slStride])
                }
            }
        }
    }
}
