import Foundation
import Darwin
import CoreML
import Metal
import MLX
import MLXNN
import MLXLMCommon
import Tokenizers

let modelID = "google/embeddinggemma-2"
// Byte-identical through MLX 0.33, batching and in-memory media (embedding SPEC §1); Rust's MODEL_VERSION equals it.
let modelVersion = "914f7f89142e33e77833254d9c9b90c3cef7303b:mlx-swift-c53d7d48:bf16:native-v2:input-v1"
// What runs: MLX Swift release, the MLX Swift LM revision with its local 0.33 patch, precision. Rust's WORKER_RUNTIME.
let runtimeVersion = "mlx-swift-0.33.0:mlx-swift-lm-c53d7d48-p033:bf16"

@_silgen_name("proc_pid_rusage")
private func processUsage(_ pid: Int32, _ flavor: Int32, _ info: UnsafeMutableRawPointer) -> Int32

struct Usage: Codable {
    let cpu_s: Double
    let footprint_bytes: UInt64
    let peak_footprint_bytes: UInt64
    let energy_j: Double?
    static func current() -> Self {
        var raw = [UInt64](repeating: 0, count: 128)
        let energy = raw.withUnsafeMutableBytes { processUsage(getpid(), 6, $0.baseAddress!) == 0 }
        if !energy { _ = raw.withUnsafeMutableBytes { processUsage(getpid(), 4, $0.baseAddress!) } }
        var timebase = mach_timebase_info_data_t()
        mach_timebase_info(&timebase)
        return .init(cpu_s: Double(raw[2] + raw[3]) * Double(timebase.numer) / Double(timebase.denom) / 1e9,
            footprint_bytes: raw[9], peak_footprint_bytes: raw[30], energy_j: energy ? Double(raw[42]) / 1e9 : nil)
    }
}
struct MemoryState {
    /// Memory the system can hand out without swapping: free (with speculative) and purgeable pages, plus the
    /// inactive pages that are file-backed (at most min(inactive, file-backed); inactive anonymous memory would have
    /// to be compressed or swapped, so it is not counted). Free pages alone stay low on a busy Mac with tens of GB
    /// of reclaimable cache (18 Oct: admission refused at 86 GB available).
    let free: UInt64
    let swap: UInt64
    static func current() throws -> Self {
        var vm = vm_statistics64_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<vm_statistics64_data_t>.size / MemoryLayout<integer_t>.size)
        let result = withUnsafeMutablePointer(to: &vm) { pointer in
            pointer.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                host_statistics64(mach_host_self(), HOST_VM_INFO64, $0, &count)
            }
        }
        var swap = xsw_usage(), size = MemoryLayout<xsw_usage>.size
        guard result == KERN_SUCCESS, sysctlbyname("vm.swapusage", &swap, &size, nil, 0) == 0 else {
            throw WorkerError.invalid("memory counters unavailable")
        }
        // host_statistics64 free_count already includes speculative pages.
        let fileInactive = min(UInt64(vm.inactive_count), UInt64(vm.external_page_count))
        let pages = UInt64(vm.free_count) + UInt64(vm.purgeable_count) + fileInactive
        return .init(free: pages * UInt64(vm_kernel_page_size), swap: swap.xsu_used)
    }
}
/// One input part. Media comes either in memory (`blob`: an index into the request's blobs, which follow its header
/// line on stdin; see `StdinReader` and `crates/archive/src/embedding_media.rs`) or, as the fallback, from a file
/// (`path`). An image with `width` and `height` is model-size RGB (3 bytes a pixel), else encoded image bytes; audio
/// is mono 16 kHz little-endian f32 either way.
struct Part: Codable {
    let type: String
    var text: String?
    let path: String?
    var frames: [String]?
    var blob: Int? = nil
    var width: Int? = nil
    var height: Int? = nil
}
struct Input: Codable {
    var parts: [Part]
    let query: Bool
    let weight: Float
}
struct Request: Codable {
    let id: UInt64
    var inputs: [Input]? = nil
    var items: [[Input]]? = nil
    let dimensions: Int?
    let op: String?
    /// Lab only (HEIMDALL_EMBED_LAB=1): mixed-precision spec / fast parts for this process.
    var quant: String? = nil
    var fast: String? = nil
    /// Byte lengths of the blobs that follow this header line, in order.
    var blobs: [Int]? = nil
    /// `{"op":"mode"}`: the throughput knobs to use from now on (`Throughput`); a missing one keeps its value.
    var rows: Int? = nil
    var tokens: Int? = nil
    var vision_rows: Int? = nil
    var pipelined: Bool? = nil
    var cache_mb: Int? = nil
    var backend: String? = nil
    /// `{"op":"mode","bulk":true}`: explicit bulk GPU fast mode for an admitted backfill.
    var bulk: Bool? = nil
    var fused_trunk: Bool? = nil
}

/// How much one batch request may hold and how its groups run (12 Dec, lab/embeddings-speed-2026-12-12). The
/// defaults are the shipped shape: 8 items a request, length groups of at most 8 rows and 8,192 padded tokens, 4
/// still images a vision call, each group read back before the next is queued. The host picks other values per power
/// source with `{"op":"mode"}` (speed mode on the charger, efficiency mode on battery); HEIMDALL_EMBED_ROWS,
/// HEIMDALL_EMBED_TOKENS, HEIMDALL_EMBED_VISION_ROWS and HEIMDALL_EMBED_PIPELINE=1 set the start values (lab).
/// None of them changes the model: only batch shapes, which move vectors within the spread the index already holds
/// between batch 1 and batch 8 (the gate in the lab folder checks each setting against real search questions).
struct Throughput: Codable, Equatable {
    var rows = 8
    var tokens = 8192
    var vision_rows = 4
    var pipelined = false
    static let maxRows = 128
    static let maxTokens = 65536
    static let maxVisionRows = 16
    func clamped() -> Throughput {
        Throughput(rows: min(max(rows, 1), Self.maxRows), tokens: min(max(tokens, 8192), Self.maxTokens),
                   vision_rows: min(max(vision_rows, 1), Self.maxVisionRows), pipelined: pipelined)
    }
    static func from(environment: [String: String]) -> Throughput {
        var t = Throughput()
        if let v = environment["HEIMDALL_EMBED_ROWS"].flatMap(Int.init) { t.rows = v }
        if let v = environment["HEIMDALL_EMBED_TOKENS"].flatMap(Int.init) { t.tokens = v }
        if let v = environment["HEIMDALL_EMBED_VISION_ROWS"].flatMap(Int.init) { t.vision_rows = v }
        if environment["HEIMDALL_EMBED_PIPELINE"] == "1" { t.pipelined = true }
        return t.clamped()
    }
    /// A mode request applied over the current knobs. `"bulk": true` defaults unset fields to the bulk GPU fast shape.
    func applying(_ request: Request) -> Throughput {
        let base = (request.bulk == true)
            ? Throughput(rows: 64, tokens: 32768, vision_rows: 8, pipelined: true)
            : self
        return Throughput(rows: request.rows ?? base.rows, tokens: request.tokens ?? base.tokens,
                          vision_rows: request.vision_rows ?? base.vision_rows,
                          pipelined: request.pipelined ?? base.pipelined).clamped()
    }
}
/// The part of a header the reader needs before anything else: how many bytes follow it.
struct Framing: Decodable { var blobs: [Int]? = nil }
struct Stats: Codable { let seconds: Double; let tokens: Int; let windows: Int; var groups: Int? = nil }
struct Reply: Codable {
    let id: UInt64?
    var vector: [Float]? = nil
    var vectors: [[Float]?]? = nil
    var errors: [String?]? = nil
    var fast: [String]? = nil
    var quant_bytes: Int? = nil
    /// MLX allocator: active, cache and peak bytes (peak since the last lab reset).
    var mlx: [String: Int]? = nil
    var stats: Stats? = nil
    var model_id: String? = nil
    var model_version: String? = nil
    var runtime: String? = nil
    var usage: Usage? = nil
    var throughput: Throughput? = nil
    var cache_limit_bytes: Int? = nil
    var backend: String? = nil
    var fused_checked: Bool? = nil
    var error: String? = nil
}

// Lab-only phase attribution (HEIMDALL_EMBED_PROFILE=1): forces an eval at each
// phase boundary, so its totals are attribution, never serving timings.
final class Profile {
    static let enabled = ProcessInfo.processInfo.environment["HEIMDALL_EMBED_PROFILE"] == "1"
    static var phases: [String: Double] = [:]
    static var last = 0.0
    static func start() { phases = [:]; last = ProcessInfo.processInfo.systemUptime }
    static func mark(_ name: String, _ arrays: MLXArray...) {
        guard enabled else { return }
        if !arrays.isEmpty { eval(arrays) }
        let now = ProcessInfo.processInfo.systemUptime
        phases[name, default: 0] += (now - last) * 1000; last = now
    }
    static func flush() {
        guard enabled, let data = try? JSONEncoder().encode(phases) else { return }
        FileHandle.standardError.write(data + Data([10]))
    }
}

/// Prompt token IDs without re-tokenizing thousands of media placeholders: text
/// runs are encoded exactly as the tokenizer splits them at added tokens, and
/// placeholder IDs are spliced between them. HEIMDALL_EMBED_TOKENIZE=check also
/// encodes the full prompt string and fails on any difference (lab gate).
struct Prompt {
    static let check = ProcessInfo.processInfo.environment["HEIMDALL_EMBED_TOKENIZE"] == "check"
    let runtime: Runtime
    var pending: String
    var full: String
    var body: [Int] = []
    init(runtime: Runtime, prefix: String) { self.runtime = runtime; pending = prefix; full = Self.check ? prefix : "" }
    mutating func text(_ value: String) { pending += value; if Self.check { full += value } }
    mutating func flush() {
        if !pending.isEmpty { body += runtime.tokenizer.encode(text: pending, addSpecialTokens: false) }
        pending = ""
    }
    mutating func media(open: String, token: String, count: Int, close: String) {
        flush()
        body.append(runtime.specialID(open))
        body += [Int](repeating: runtime.specialID(token), count: count)
        body.append(runtime.specialID(close))
        if Self.check { full += open + String(repeating: token, count: count) + close }
    }
    mutating func ids() throws -> [Int] {
        flush()
        let ids = runtime.bos + body + runtime.eos
        if Self.check && ids != runtime.tokenizer.encode(text: full, addSpecialTokens: true) {
            throw WorkerError.invalid("spliced prompt IDs differ from full-prompt tokenization")
        }
        return ids
    }
}

/// MLX's buffer cache. MLX keeps freed GPU buffers for reuse up to `Memory.cacheLimit`, so between requests the helper
/// held the last request's dead activations (up to the old 2 GiB cap) as GPU memory on top of the 1.5 GB of weights.
/// Serving caps the cache at `capped`. Within a warm burst (requests back to back) the cache is kept; once no request
/// has arrived for `idleSeconds` it goes back to the system, so an idle helper holds the weights (embedding SPEC §3
/// "Batching"; until 8 Dec it was cleared after every request). HEIMDALL_EMBED_CACHE_MB (lab A/B only): a number of MB,
/// or `legacy` for the old policy (min(2 GiB, max(256 MB, free/16)), never cleared).
enum CachePolicy: Equatable {
    case capped(Int)
    case legacy
    /// 256 MB. Measured 30 Oct (lab/memory-cache/README.md, helpers interleaved, M5 Max in use): short inputs cost
    /// nothing; a 2,853-token text took 66 ms against the old policy's 56 (64 MB: 92 ms, 1 GiB: 65 ms, no better);
    /// vectors bit-identical. The clear is what frees the memory; a larger cap only refills after it.
    static let defaultBytes = 256 << 20
    /// No request for this long ends a burst. The app sends the next batch as soon as its media is ready (an HEVC
    /// decode takes up to a few hundred ms), so a gap this long means the queue ran dry.
    static let idleSeconds = 2.0
    /// Set by `{"op":"mode","cache_mb":N}` (the host's power mode); wins over the environment.
    nonisolated(unsafe) static var override: CachePolicy? = nil
    static var current: CachePolicy { override ?? parse(ProcessInfo.processInfo.environment["HEIMDALL_EMBED_CACHE_MB"]) }
    static func parse(_ value: String?) -> CachePolicy {
        guard let value, !value.isEmpty else { return .capped(defaultBytes) }
        if value == "legacy" { return .legacy }
        return Int(value).map { .capped(max(0, $0) << 20) } ?? .capped(defaultBytes)
    }
    func limit(free: UInt64) -> Int {
        switch self {
        case .capped(let bytes): return bytes
        case .legacy: return Int(min(2 << 30, max(256 << 20, free / 16)))
        }
    }
    /// After a burst: the cache goes back to the system (not under `legacy`).
    func release() { if self != .legacy { Memory.clearCache() } }
}

private final class GPUWeights {
    let model: MLXLMCommon.EmbeddingGemma2
    let media = Media()
    let audioEncoder: AudioEncoder?
    let trunk: Trunk?
    var visionOriginals: [String: Linear] = [:]
    var compiledVision: (@Sendable (MLXArray) -> MLXArray)?
    init(directory: URL, memory: MemoryState, cacheLimit: Int) throws {
        Memory.memoryLimit = min(6 << 30, max(2 << 30, Int(memory.free / 4)))
        Memory.cacheLimit = cacheLimit
        let configuration = try JSONDecoder().decode(EmbeddingGemma2Configuration.self,
            from: Data(contentsOf: directory.appendingPathComponent("config.json")))
        model = MLXLMCommon.EmbeddingGemma2(configuration)
        // Eager components avoid async GPU state crossing request threads.
        try loadWeights(modelDirectory: directory, model: model, componentLoading: .immediate)
        model.update(parameters: model.parameters().mapValues { $0.dtype.isFloatingPoint ? $0.asType(.bfloat16) : $0 })
        eval(model)
        Memory.clearCache()
        // Lab A/B controls only: HEIMDALL_EMBED_TRUNK=upstream (mlx-swift-lm graph) or
        // exact (native trunk without the tile kernels), HEIMDALL_EMBED_AUDIO=upstream.
        let environment = ProcessInfo.processInfo.environment
        let rootConfig = try JSONSerialization.jsonObject(with: Data(contentsOf: directory.appendingPathComponent("config.json"))) as? [String: Any] ?? [:]
        let parameters = Dictionary(uniqueKeysWithValues: model.parameters().flattened())
        trunk = environment["HEIMDALL_EMBED_TRUNK"] == "upstream" ? nil
            : try Trunk(parameters: parameters, config: rootConfig, options: environment["HEIMDALL_EMBED_TRUNK"] == "exact" ? [] : .all)
        if let trunk { Compiled.eps = trunk.eps }
        if environment["HEIMDALL_EMBED_AUDIO"] == "upstream" {
            audioEncoder = nil
        } else {
            let audioConfig = try JSONDecoder().decode(AudioConfig.self, from: JSONSerialization.data(withJSONObject: rootConfig["audio_config"] ?? [:]))
            audioEncoder = try AudioEncoder(parameters: parameters, config: audioConfig)
        }
    }
}

final class Runtime {
    private let residency = EmbeddingResidency()
    private var gpu: GPUWeights { residency.owner as! GPUWeights }
    var model: MLXLMCommon.EmbeddingGemma2 { gpu.model }
    var media: Media { gpu.media }
    var audioEncoder: AudioEncoder? { gpu.audioEncoder }
    var trunk: Trunk? { gpu.trunk }
    let tokenizer: any Tokenizers.Tokenizer
    let bos: [Int], eos: [Int]
    var specials: [String: Int] = [:]
    func specialID(_ token: String) -> Int { specials[token]! }
    /// Swap samples of the last `swapWindow` seconds: growth above the window's lowest sample pauses embedding. A
    /// single increase trips it; swap another process added once stops the index for at most the
    /// window, not the rest of the session.
    var swapSamples: [(time: Double, swap: UInt64)]
    static let swapWindow = 120.0
    let footprintLimit: UInt64
    var lastAdmission = 0.0
    /// Free memory needed to load: the per-request floor (4 GiB, `admit`) plus the loaded weights' footprint
    /// (1.8 GB, rounded up to 2 GiB), so a load that starts also passes its own first admission. Measured 30 Oct
    /// (lab/memory-cache/README.md): weights 1.50 GB, 1.80 GB footprint after load, peak 3.16 GB over a burst of
    /// texts up to 2,853 tokens and a 1080p screen. It was 8 GiB until 14 Nov (VM run: refused on a 16 GB Mac).
    /// The host mirrors it (`embedding::ADMISSION_GIB`) and reads exit code 75 as this refusal.
    static let admissionBytes: UInt64 = 6 << 30
    // Compiled in Fast.swift owns process-lifetime static MLX closures. Never instantiate
    // them in a switchable worker. The isolated GPU-only gate child still tests
    // them. Vision compilation is instance-owned and is released on transition.
    private var gateChild = false
    var fast: Fast = .plain {
        didSet { if !gateChild { fast.compiled = false } }
    }
    var quantSpec: [String: Int] = [:]
    var visionOriginals: [String: Linear] {
        get { gpu.visionOriginals }
        set { gpu.visionOriginals = newValue }
    }
    var compiledVision: (@Sendable (MLXArray) -> MLXArray)? {
        get { gpu.compiledVision }
        set { gpu.compiledVision = newValue }
    }
    /// The first multi-row group of this process is compared with its B=1 vector.
    var batchChecked = false
    var fusedChecked = false
    var usedGPU = false
    /// Batch shape and group overlap (`Throughput`); the host changes it with `{"op":"mode"}`.
    var throughput = Throughput.from(environment: ProcessInfo.processInfo.environment)
    /// Weights directory (used to locate sibling `ane/` Core ML bundles and mmap `embed_tokens`).
    let weightsDirectory: URL
    /// Active compute backend (`"gpu"` or `"ane"`).
    var backendMode = "gpu"
    /// Bulk GPU trunk optimizations (fused qkv/gateUp GEMMs).
    var fusedTrunk = false
    private var rejectedANE = false
    private var failedPrediction = false
    private var parity: EmbeddingParity?
    private var resolvedFast = false
    private(set) var mlxInitialized = false
    var gpuResident: Bool { residency.current == .gpu }
    var cacheLimit: Int
    var bulkRequested = false
    /// The current request's blobs (`Part.blob` indexes them); replaced for every request.
    var blobs: [Data] = []
    func blob(_ part: Part) throws -> Data? {
        guard let index = part.blob else { return nil }
        guard index >= 0, index < blobs.count else { throw WorkerError.invalid("missing media blob") }
        return blobs[index]
    }
    /// Mono 16 kHz samples of an audio part, from its blob or its file.
    func audioSamples(_ part: Part) throws -> [Float] {
        if let data = try blob(part) { return try Media.samples(data: data) }
        guard let path = part.path else { throw WorkerError.invalid("missing audio path") }
        return try Media.samples(path)
    }
    /// Sample count of an audio part without reading it (blob length or file size, 4 bytes a sample).
    func audioSampleCount(_ part: Part) throws -> Int {
        if let data = try blob(part) { return data.count / 4 }
        guard let path = part.path else { throw WorkerError.invalid("missing audio path") }
        return ((try FileManager.default.attributesOfItem(atPath: path)[.size] as? NSNumber)?.intValue ?? 0) / 4
    }
    func hasImage(_ part: Part) -> Bool { part.path != nil || part.blob != nil }
    func imageSource(_ part: Part) throws -> Media.Source {
        if let data = try blob(part) {
            if let width = part.width, let height = part.height { return .pixels(data, width: width, height: height) }
            return .encoded(data)
        }
        guard let path = part.path else { throw WorkerError.invalid("missing image path") }
        if let width = part.width, let height = part.height {
            return .pixels(try Data(contentsOf: URL(fileURLWithPath: path)), width: width, height: height)
        }
        return .path(path)
    }
    init(directory: URL, tokenizer: any Tokenizers.Tokenizer) throws {
        self.weightsDirectory = directory
        let memory = try MemoryState.current()
        guard memory.free >= Self.admissionBytes else { throw WorkerError.invalid("embedding admission needs \(Self.admissionBytes >> 30) GiB free") }
        cacheLimit = CachePolicy.current.limit(free: memory.free)
        swapSamples = [(ProcessInfo.processInfo.systemUptime, memory.swap)]
        // A quarter of what was free, but never under the measured peak (3.16 GB): at the 6 GiB floor a quarter
        // (1.5 GiB) is under the loaded weights' own footprint (1.8 GB) and every request would be refused.
        footprintLimit = min(8 << 30, max(4 << 30, memory.free / 4))
        self.tokenizer = tokenizer

        // Added-token IDs and the post-processor's single-sequence wrapping.
        let empty = tokenizer.encode(text: "", addSpecialTokens: true)
        guard empty.count == 2 else { throw WorkerError.invalid("unexpected tokenizer post-processing") }
        bos = [empty[0]]; eos = [empty[1]]
        for token in ["<|image>", "<|image|>", "<image|>", "<|audio>", "<|audio|>", "<audio|>", "<|video|>"] {
            let ids = tokenizer.encode(text: token, addSpecialTokens: false)
            guard ids.count == 1 else { throw WorkerError.invalid("media token is not one added token") }
            specials[token] = ids[0]
        }
        try admit(force: true)
    }

    private func transition(_ next: EmbeddingResidency.Backend?, load: () throws -> AnyObject? = { nil }) throws {
        try residency.select(next, drain: { old in
            if old == .gpu && mlxInitialized {
                MLX.Stream.gpu.synchronize()
                MLX.Stream.cpu.synchronize()
                WindowPlan.shared.clear()
                batchChecked = false
                fusedChecked = false
            }
        }, clear: { old in
            if old == .gpu && mlxInitialized { Memory.clearCache() }
        }, load: load)
    }

    private func checkLoad() throws -> MemoryState {
        try admit(force: true)
        let memory = try MemoryState.current()
        guard memory.free >= Self.admissionBytes else { throw WorkerError.invalid("embedding admission needs 6 GiB free") }
        return memory
    }

    func requireGPU(selfTest: Bool = false, reference: Bool = false) throws {
        if gpuResident { return }
        if #available(macOS 15.0, *), failedPrediction {
            // Invalidate only after the final Core ML borrower and pool have left.
            try transition(nil)
            invalidateANE()
            backendMode = "gpu"
        }
        try transition(.gpu) {
            _ = try checkLoad()
            if !resolvedFast && !reference {
                gateChild = selfTest
                fast = selfTest ? .plain : Gate.resolve(weights: weightsDirectory)
                resolvedFast = true
                fusedTrunk = bulkRequested && fast.batch
            }
            let memory = try checkLoad()
            mlxInitialized = true
            return try GPUWeights(directory: weightsDirectory, memory: memory, cacheLimit: cacheLimit)
        }
        do {
            if !reference && !quantSpec.isEmpty { try applyQuant(quantSpec) }
            try admit(force: true)
        } catch {
            try transition(nil)
            throw error
        }
    }

    @available(macOS 15.0, *)
    private var activeANE: ANEBackend? { residency.owner as? ANEBackend }

    @available(macOS 15.0, *)
    private func loadANE() throws {
        try transition(.ane) {
            _ = try checkLoad()
            return ANEBackend.loadIfAvailable(weightsDirectory: weightsDirectory)
        }
        guard residency.current == .ane else {
            invalidateANE()
            throw WorkerError.invalid("ANE load failed")
        }
    }

    @available(macOS 15.0, *)
    private func invalidateANE() {
        failedPrediction = false
        rejectedANE = true
        parity = nil
        ANEConversion.invalidate(weightsDirectory: weightsDirectory)
    }

    /// The requested mode survives overflow. Only the next request can return to
    /// ANE, after all pending GPU groups, their arrays and the request pool are gone.
    func beginEmbedding() throws {
        usedGPU = false
        if backendMode == "ane", residency.current != .ane { try setBackend("ane") }
        if backendMode == "gpu" { try requireGPU() }
    }

    func setBackend(_ requested: String) throws {
        backendMode = "gpu"
        guard #available(macOS 15.0, *), requested == "ane", !rejectedANE,
              ProcessInfo.processInfo.environment["HEIMDALL_EMBED_SAFE"] != "1",
              EmbeddingCapabilities.canTryANE(arm64: EmbeddingCapabilities.arm64,
                neuralEngine: MLModel.availableComputeDevices.contains {
                    if case .neuralEngine = $0 { return true }; return false
                }) else {
            if !gpuResident { try transition(nil) }
            if requested == "ane", !rejectedANE, ProcessInfo.processInfo.environment["HEIMDALL_EMBED_SAFE"] != "1" {
                rejectedANE = true
                ANEConversion.invalidate(weightsDirectory: weightsDirectory)
            }
            return
        }
        do {
            if residency.current != .ane {
                try loadANE()
                do { try verifyANE() }
                catch {
                    try transition(nil)
                    if error.localizedDescription.hasPrefix("embedding admission needs") ||
                        error.localizedDescription.hasPrefix("embedding paused:") { throw error }
                    if !rejectedANE { invalidateANE() }
                    throw error
                }
            }
            backendMode = "ane"
        } catch {
            try transition(nil)
            if !rejectedANE { throw error }
            fputs("ANE unavailable: \(error.localizedDescription)\n", stderr)
        }
    }

    @available(macOS 15.0, *)
    private func parityKey(assets: URL) -> [String] {
        let binary = URL(fileURLWithPath: CommandLine.arguments[0]).resolvingSymlinksInPath()
        guard let attrs = try? FileManager.default.attributesOfItem(atPath: binary.path),
              let date = attrs[.modificationDate] as? Date else { return [] }
        return (try? EmbeddingParity.identity(weights: weightsDirectory,
            assets: assets,
            build: "\(modelVersion)|\(Gate.osBuild())|\(binary.path)|\(date.timeIntervalSince1970.bitPattern)")) ?? []
    }

    @available(macOS 15.0, *)
    private func textBucket(_ count: Int) -> String? {
        // Match ANEBackend.specFor, which skips the 32-token bucket even for short prompts.
        (Array(ANEBackend.textSpecs.dropFirst()) + [ANEBackend.audioSpec]).first { count <= $0.seqLen }?.name
    }

    private func permitted(_ key: String) -> Bool { parity?.permits(key) == true }

    @available(macOS 15.0, *)
    private func verifyANE() throws {
        guard let assets = activeANE?.directory else { throw WorkerError.invalid("missing ANE metadata") }
        let key = parityKey(assets: assets)
        // The host normally supplies a state directory. A standalone worker
        // can also keep its verdict beside its own generated bundles.
        let generated = FileManager.default.fileExists(atPath: assets.appendingPathComponent(".generated-by-heimdall").path)
        let state = Gate.stateFile?.deletingLastPathComponent() ?? (generated ? assets : nil)
        let file = state?.appendingPathComponent("embedding-ane-parity.json")
        let specs = Array(ANEBackend.textSpecs.dropFirst()) + [ANEBackend.audioSpec]
        // Only the shared text trunk is mandatory. A failed media probe routes that tower to Metal.
        let required = Set(specs.map { $0.name })
        if parity?.matches(key, required: required) == true { return }
        if let file, let data = try? Data(contentsOf: file),
           let saved = try? JSONDecoder().decode(EmbeddingParity.self, from: data), saved.matches(key, required: required) {
            parity = saved
            return
        }
        // Only CPU arrays cross this boundary. Do not retain ANEBackend in this frame.
        let original = blobs
        let previousGPU = usedGPU
        defer { blobs = original; usedGPU = previousGPU }
        blobs = []
        var probes = [String: Input]()
        if activeANE?.hasVisionAsset == true {
            var image = Part(type: "image", text: nil, path: nil, frames: nil, blob: blobs.count)
            image.width = 960; image.height = 624
            var rgb = Data(count: 960 * 624 * 3)
            for i in rgb.indices { rgb[i] = UInt8(truncatingIfNeeded: (i / 3) ^ (i / 2880) ^ (i % 3 * 73)) }
            blobs.append(rgb)
            probes["image"] = Input(parts: [image], query: false, weight: 1)
        }
        if activeANE?.hasAudioAsset == true {
            for (name, count) in [("audio", 48_000), ("audio20", 320_000)] {
                let audio = Part(type: "audio", text: nil, path: nil, frames: nil, blob: blobs.count)
                var pcm = [Float](repeating: 0, count: count)
                for i in pcm.indices { pcm[i] = 0.2 * sin(Float(i) * 0.05) + 0.05 * sin(Float(i) * 0.31) }
                blobs.append(pcm.withUnsafeBytes { Data($0) })
                probes[name] = Input(parts: [audio], query: false, weight: 1)
            }
        }
        var ids = [String: [Int]]()
        let seed = textTokens(" Heimdall parity test.")
        guard !seed.isEmpty else { throw WorkerError.invalid("empty parity prompt") }
        for spec in specs {
            ids[spec.name] = bos + (0..<(spec.seqLen - 5)).map { seed[$0 % seed.count] } + eos
        }
        let vectors = autoreleasepool { () -> [String: [Float]] in
            var out = [String: [Float]]()
            guard let ane = activeANE else { return out }
            for (name, tokens) in ids { out[name] = try? ane.embedText(tokens) }
            for (name, input) in probes { out[name] = try? tryEmbedSingleANE(input, ane: ane, checking: true)?.0 }
            return out
        }
        guard required.isSubset(of: vectors.keys) else {
            try transition(nil)
            invalidateANE()
            throw WorkerError.invalid("ANE probes unavailable")
        }
        try requireGPU(reference: true)
        let passed = try autoreleasepool { () throws -> Set<String> in
            let previous = fast
            fast = .plain
            defer { fast = previous }
            var passed = Set<String>()
            for (name, vector) in vectors {
                try admit(force: true)
                let media = probes[name] != nil
                do {
                    let input: Prepared
                    if let tokens = ids[name] { input = Prepared(ids: tokens, soft: []) }
                    else if let probe = probes[name] { input = try prepare([probe])[0] }
                    else { continue }
                    if EmbeddingParity.accepts(vector, reference: try trunkVector(input), media: media, cosine: Gate.cosine) {
                        passed.insert(name)
                    }
                } catch {
                    // A missing media reference cannot certify this tower. Resource pauses still propagate.
                    guard media, !error.localizedDescription.hasPrefix("embedding admission needs"),
                          !error.localizedDescription.hasPrefix("embedding paused:") else { throw error }
                    fputs("ANE reference unavailable for \(name): \(error.localizedDescription)\n", stderr)
                }
            }
            return passed
        }
        try transition(nil)
        guard required.isSubset(of: passed), !key.isEmpty, parityKey(assets: assets) == key else {
            invalidateANE()
            throw WorkerError.invalid("ANE parity failed or assets changed")
        }
        try loadANE()
        guard parityKey(assets: assets) == key else {
            try transition(nil)
            invalidateANE()
            throw WorkerError.invalid("ANE assets changed during verification")
        }
        parity = EmbeddingParity(identity: key, passed: passed)
        if !key.isEmpty, let file, let parity, let data = try? JSONEncoder().encode(parity) {
            try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? data.write(to: file, options: .atomic)
        }
    }

    /// Only call after checking input geometry. A nil here means a lazy model
    /// failed to load, as opposed to a valid request too large for this route.
    private func prediction<T>(checking: Bool, _ work: () throws -> T?) rethrows -> T? {
        do {
            let result = try work()
            if result == nil && !checking { failedPrediction = true }
            return result
        } catch {
            if !checking { failedPrediction = true }
            throw error
        }
    }

    /// Try embedding one input completely on ANE (text, 960x624 screen, or <=20s audio); nil falls back to MLX GPU.
    @available(macOS 15.0, *)
    func tryEmbedSingleANE(_ input: Input, ane: ANEBackend, checking: Bool = false) throws -> ([Float], Int)? {
        let prefix = input.query ? "task: search result | query: " : "title: none | text: "
        let hasImagePart = input.parts.contains { $0.type == "image" }
        let hasAudioPart = input.parts.contains { $0.type == "audio" }
        let hasVideoPart = input.parts.contains { $0.type == "video" }
        guard input.parts.allSatisfy({ ["text", "audio", "image"].contains($0.type) && ($0.type != "text" || $0.text != nil) }) else { return nil }
        if !checking && ((hasImagePart && !permitted("image")) || (hasAudioPart && !permitted("audio"))) { return nil }
        if hasVideoPart || (hasImagePart && hasAudioPart) { return nil }

        if !hasImagePart && !hasAudioPart {
            var prompt = Prompt(runtime: self, prefix: prefix)
            for part in input.parts where part.type == "text" { prompt.text(part.text ?? "") }
            let ids = try prompt.ids()
            guard let name = textBucket(ids.count), permitted(name),
                  let vec = try prediction(checking: checking, { try ane.embedText(ids) }) else { return nil }
            return (vec, ids.count)
        }

        if hasImagePart {
            guard ane.hasVisionAsset else { return nil }
            let imgParts = input.parts.filter { $0.type == "image" }
            guard imgParts.count == 1, hasImage(imgParts[0]) else { return nil }
            let (pixels, height, width) = try Media.imagePixels(try imageSource(imgParts[0]), budget: 280)
            guard width == 960 && height == 624 else { return nil }
            var prompt = Prompt(runtime: self, prefix: prefix)
            var softOffset = 0
            for part in input.parts {
                if part.type == "text" { prompt.text(part.text ?? "") }
                else if part.type == "image" {
                    prompt.flush()
                    softOffset = bos.count + prompt.body.count + 1 // +1 for <|image>
                    prompt.media(open: "<|image>", token: "<|image|>", count: 260, close: "<image|>")
                }
            }
            let ids = try prompt.ids()
            guard ids.count <= ANEBackend.screenSpec.seqLen,
                  let vec = try prediction(checking: checking, {
                      try ane.embedScreen960x624(pixels: pixels, ids: ids, softOffset: softOffset)
                  }) else { return nil }
            return (vec, ids.count)
        }

        if hasAudioPart {
            guard ane.hasAudioAsset else { return nil }
            var prompt = Prompt(runtime: self, prefix: prefix)
            var spans: [(offset: Int, count: Int, soft: MLMultiArray)] = []
            for part in input.parts {
                if part.type == "text" { prompt.text(part.text ?? "") }
                else if part.type == "audio" {
                    let samples = try audioSamples(part)
                    let melFrames = max(0, (samples.count + 160 - 321) / 160 + 1)
                    if melFrames == 0 {
                        prompt.media(open: "<|audio>", token: "<|audio|>", count: 0, close: "<audio|>")
                        continue
                    }
                    guard melFrames <= 2000,
                          let encoded = try prediction(checking: checking, { try ane.encodeAudioPart(samples) }) else { return nil }
                    prompt.flush()
                    let offset = bos.count + prompt.body.count + 1 // +1 for <|audio>
                    spans.append((offset: offset, count: encoded.nTok, soft: encoded.soft))
                    prompt.media(open: "<|audio>", token: "<|audio|>", count: encoded.nTok, close: "<audio|>")
                }
            }
            let ids = try prompt.ids()
            guard ids.count <= ANEBackend.audioSpec.seqLen,
                  let vec = try prediction(checking: checking, { try ane.embedAudioSpliced(ids: ids, spans: spans) }) else { return nil }
            return (vec, ids.count)
        }

        return nil
    }
    func admit(force: Bool = false) throws {
        let now = ProcessInfo.processInfo.systemUptime
        if !force && now - lastAdmission < 0.5 { return }
        let memory = try MemoryState.current()
        swapSamples.removeAll { now - $0.time > Self.swapWindow }
        swapSamples.append((now, memory.swap))
        let lowest = swapSamples.map(\.swap).min() ?? memory.swap
        let swapGrowing = memory.swap > lowest
        guard memory.free >= 4 << 30, !swapGrowing,
              Usage.current().footprint_bytes <= footprintLimit else {
            // Keep the weights resident; give the scratch buffers back while paused.
            if gpuResident { Memory.clearCache() }
            throw WorkerError.invalid("embedding paused: low free memory, swap growth or bounded footprint exceeded")
        }
        // Only a passed check is remembered: a refused one is checked again on the next call.
        lastAdmission = now
    }
    func textTokens(_ text: String) -> [Int] { tokenizer.encode(text: text, addSpecialTokens: false) }
    func windows(_ item: Input) throws -> [Input] {
        var parts: [(Part, Int)] = []
        for part in item.parts {
            switch part.type {
            case "text":
                guard let text = part.text else { throw WorkerError.invalid("missing text") }
                guard !["<|image|>", "<|audio|>", "<|video|>"].contains(where: text.contains) else {
                    throw WorkerError.invalid("literal model media token in text")
                }
                let n = textTokens(text).count
                if n <= 1024 { parts.append((part, n)); continue }
                // Split original Unicode text, never decode/reword tokens or drop a tail.
                let boundaries = Array(text.indices) + [text.endIndex]
                var start = 0
                while start < boundaries.count - 1 {
                    var low = start + 1, high = boundaries.count - 1
                    while low < high {
                        let middle = (low + high + 1) / 2
                        if textTokens(String(text[boundaries[start]..<boundaries[middle]])).count <= 1024 { low = middle } else { high = middle - 1 }
                    }
                    var chunk = part
                    chunk.text = String(text[boundaries[start]..<boundaries[low]])
                    parts.append((chunk, textTokens(chunk.text!).count)); start = low
                }
            case "audio":
                parts.append((part, (try audioSampleCount(part) + 639) / 640 + 2))
            case "image": parts.append((part, 282))
            case "video":
                guard let frames = part.frames, !frames.isEmpty, frames.count <= 256 else { throw WorkerError.invalid("invalid video frames") }
                for i in stride(from: 0, to: frames.count, by: 20) {
                    var chunk = part; chunk.frames = Array(frames[i..<min(i + 20, frames.count)])
                    parts.append((chunk, chunk.frames!.count * 142))
                }
            default: throw WorkerError.invalid("unsupported input part")
            }
        }
        var output: [Input] = [], current: [Part] = [], count = 0
        for (part, cost) in parts {
            guard cost <= 6000 else { throw WorkerError.invalid("single media part exceeds bounded context") }
            if !current.isEmpty && count + cost > 6000 { output.append(Input(parts: current, query: item.query, weight: item.weight)); current = []; count = 0 }
            current.append(part); count += cost
        }
        if !current.isEmpty { output.append(Input(parts: current, query: item.query, weight: item.weight)) }
        return output
    }
    struct Prepared { let ids: [Int]; let soft: [MLXArray] }

    /// Audio features per mel part; all parts of one input share one padded encoder call.
    func encodeAudio(_ mels: [MLXArray]) throws -> [MLXArray] {
        guard !mels.isEmpty else { return [] }
        guard let audioEncoder else {
            return try mels.map { mel in
                guard let encoded = try model.audioFeatures(mel) else { throw WorkerError.invalid("audio encoder unavailable") }
                guard encoded.dim(1) == AudioEncoder.tokens(frames: mel.dim(0)) else { throw WorkerError.invalid("audio token geometry") }
                return encoded.reshaped(-1, 512)
            }
        }
        let encoded = audioEncoder(mels, kernel: fast.audioKernel)
        var offset = 0
        return mels.map { mel in
            let count = AudioEncoder.tokens(frames: mel.dim(0))
            defer { offset += count }
            return encoded[offset..<(offset + count)]
        }
    }

    /// Media encoders and prompt IDs for each input; audio of all inputs is encoded together.
    func prepare(_ inputs: [Input]) throws -> [Prepared] {
        try requireGPU()
        var mels: [MLXArray] = [], audioTokens: [[Int]] = []
        for input in inputs {
            var tokens: [Int] = []
            for part in input.parts where part.type == "audio" {
                try admit()
                let samples = try audioSamples(part)
                Profile.mark("audio_read")
                let frames = media.audio(samples).asType(.bfloat16)
                Profile.mark("audio_mel", frames)
                tokens.append(frames.dim(0) == 0 ? 0 : AudioEncoder.tokens(frames: frames.dim(0)))
                if frames.dim(0) > 0 { mels.append(frames) }
            }
            audioTokens.append(tokens)
        }
        let audio = try encodeAudio(mels)
        if !audio.isEmpty { Profile.mark("audio_encoder", audio.last!) }
        // Every image and video frame of the batch is decoded/resampled concurrently.
        var imageRequests: [(Media.Source, Int)] = []
        for input in inputs { for part in input.parts {
            if part.type == "image", hasImage(part) { imageRequests.append((try imageSource(part), 280)) }
            if part.type == "video", let frames = part.frames { imageRequests += frames.map { (Media.Source.path($0), 140) } }
        } }
        let decoded = try Media.imagePixels(imageRequests)
        var cursor = 0
        func nextImage() throws -> MLXArray {
            guard cursor < decoded.count else { throw WorkerError.invalid("missing image path") }
            let (pixels, height, width) = decoded[cursor]; cursor += 1
            return MLXArray(pixels, [1, 3, height, width])
        }
        // Batching: still images of one geometry go through the vision tower together (`throughput.vision_rows` a
        // call, 4 by default).
        var stillFeatures: [Int: MLXArray] = [:]
        if fast.batch {
            var stills: [Int] = [], index = 0
            for input in inputs { for part in input.parts {
                if part.type == "image" && hasImage(part) { stills.append(index); index += 1 }
                if part.type == "video" { index += part.frames?.count ?? 0 }
            } }
            let groups = Dictionary(grouping: stills) { "\(decoded[$0].1)x\(decoded[$0].2)" }
            let per = try MemoryState.current().free < 16 << 30 ? min(2, throughput.vision_rows) : throughput.vision_rows
            for (_, members) in groups where members.count > 1 {
                for start in stride(from: 0, to: members.count, by: per) {
                    let slice = Array(members[start..<min(start + per, members.count)])
                    let pixels = concatenated(slice.map { MLXArray(decoded[$0].0, [1, 3, decoded[$0].1, decoded[$0].2]) }, axis: 0)
                    let encoded = try visionFeatures(pixels)
                    for (offset, member) in slice.enumerated() { stillFeatures[member] = encoded[offset] }
                }
            }
        }
        var audioIndex = 0
        return try inputs.enumerated().map { inputIndex, input in
            var prompt = Prompt(runtime: self, prefix: input.query ? "task: search result | query: " : "title: none | text: ")
            var features: [MLXArray] = []
            var partIndex = 0
            for part in input.parts {
                try admit()
                switch part.type {
                case "text": prompt.text(part.text ?? "")
                case "image":
                    guard hasImage(part) else { throw WorkerError.invalid("missing image path") }
                    let slot = cursor
                    let encoded: MLXArray
                    if let batched = stillFeatures[slot] {
                        cursor += 1
                        encoded = batched.expandedDimensions(axis: 0)
                    } else {
                        let pixels = try nextImage()
                        Profile.mark("image_prep", pixels)
                        encoded = try visionFeatures(pixels)
                    }
                    features.append(encoded.reshaped(-1, 512))
                    Profile.mark("vision_encoder", encoded)
                    prompt.media(open: "<|image>", token: "<|image|>", count: encoded.dim(1), close: "<image|>")
                case "audio":
                    let count = audioTokens[inputIndex][partIndex]; partIndex += 1
                    if count == 0 { prompt.media(open: "<|audio>", token: "<|audio|>", count: 0, close: "<audio|>"); continue }
                    features.append(audio[audioIndex]); audioIndex += 1
                    prompt.media(open: "<|audio>", token: "<|audio|>", count: count, close: "<audio|>")
                case "video":
                    guard let paths = part.frames, !paths.isEmpty else { throw WorkerError.invalid("empty video") }
                    // Recorder frames are already sampled: process all, in original order.
                    let pixels = try paths.map { _ in try nextImage() }
                    Profile.mark("video_prep", pixels.first!)
                    guard pixels.allSatisfy({ $0.shape == pixels[0].shape }) else { throw WorkerError.invalid("video frames must share geometry") }
                    let encoded = try visionFeatures(concatenated(pixels, axis: 0))
                    features.append(encoded.reshaped(-1, 512))
                    Profile.mark("video_encoder", encoded)
                    for _ in paths { prompt.media(open: "<|image>", token: "<|video|>", count: encoded.dim(1), close: "<image|>") }
                default: throw WorkerError.invalid("unsupported input part")
                }
            }
            Profile.mark("host")
            let ids = try prompt.ids()
            Profile.mark("tokenize")
            guard !ids.isEmpty, ids.count <= 8192 else { throw WorkerError.invalid("context overflow") }
            return Prepared(ids: ids, soft: features)
        }
    }

    func trunkVector(_ prepared: Prepared) throws -> [Float] {
        usedGPU = true
        let inputIDs = MLXArray(prepared.ids.map(Int32.init), [1, prepared.ids.count])
        let softTokens = prepared.soft.isEmpty ? nil : concatenated(prepared.soft, axis: 0)
        let vector = trunk.map { $0(ids: inputIDs, valid: nil, soft: softTokens, fast: fast) }
            ?? model.embed(inputIds: inputIDs, attentionMask: MLXArray.ones([1, prepared.ids.count], dtype: .int32), softTokens: softTokens)
        eval(vector)
        Profile.mark("trunk")
        let values = vector.asArray(Float.self)
        guard values.count == 768, values.allSatisfy(\.isFinite), values.contains(where: { $0 != 0 }) else { throw WorkerError.invalid("nonfinite or zero embedding") }
        return values
    }

    /// Vision tower features [N, tokens, 512]; shape-compiled when that part is on.
    func visionFeatures(_ pixels: MLXArray) throws -> MLXArray {
        if fast.compiledVision {
            if compiledVision == nil {
                let model = self.model
                // MLX Swift 0.33's compile takes a @Sendable body (the lab build's one change, embed-speed-1207).
                let body: @Sendable (MLXArray) -> MLXArray = { pixels in (try? model.imageFeatures(pixels)) ?? MLXArray(Float.nan) }
                compiledVision = MLX.compile(shapeless: false, body)
            }
            let encoded = compiledVision!(pixels)
            guard encoded.ndim == 3 else { throw WorkerError.invalid("vision encoder unavailable") }
            return encoded
        }
        guard let encoded = try model.imageFeatures(pixels) else { throw WorkerError.invalid("vision encoder unavailable") }
        return encoded
    }

    /// Fast parts that produced a non-finite or zero vector: redo it plain; if plain works, the fast
    /// parts stay off for this process and this Mac's verdict.
    func guarded<T>(_ work: () throws -> T) throws -> T {
        do { return try work() }
        catch WorkerError.invalid(let message) where message == "nonfinite or zero embedding" && !fast.isPlain {
            let suspects = fast
            fast = .plain
            let value = try work()
            Gate.recordRuntimeFailure(suspects.enabled, reason: "non-finite vector, plain MLX was finite")
            return value
        }
    }

    /// One vector per item (each item = the inputs of one chunk). Items that fit one context share
    /// trunk calls in length groups; anything else (windows, errors) runs alone through `embed`.
    func embedBatch(_ items: [[Input]], dimensions: Int) throws -> ([Result<[Float], Error>], Stats) {
        var shape = throughput
        // Cap the working set on smaller or busy machines without rejecting a chip generation.
        if shape.pipelined, try MemoryState.current().free < 16 << 30 {
            if gpuResident { Memory.cacheLimit = min(Memory.cacheLimit, 256 << 20) }
            shape.rows = min(shape.rows, 8)
            shape.tokens = 8192
            shape.pipelined = false
        }
        guard [128,256,512,768].contains(dimensions), (1...max(8, throughput.rows)).contains(items.count) else { throw WorkerError.invalid("invalid embedding geometry") }
        try admit()
        let start = ProcessInfo.processInfo.systemUptime
        var results = [Result<[Float], Error>?](repeating: nil, count: items.count)
        var tokens = 0, windows = 0, groups = 0
        func alone(_ index: Int) {
            // Through `guarded`: a fast part that yields a non-finite vector is redone plain here too.
            results[index] = Result { try guarded { try embed(items[index], dimensions: dimensions) } }.map { vector, stats in
                tokens += stats.tokens; windows += stats.windows; groups += 1; return vector
            }
        }
        // Single-input items without media tokens in text, finite positive weight, audio far below the window bound.
        var candidates: [Int] = [], singles: [Int] = []
        for (index, item) in items.enumerated() {
            let simple = (fast.batch || residency.current == .ane) && item.count == 1 && item[0].weight.isFinite && item[0].weight > 0
                && item[0].parts.allSatisfy { part in
                    part.type != "text" || !["<|image|>", "<|audio|>", "<|video|>"].contains(where: (part.text ?? "").contains)
                }
                && estimatedTokens(item[0]) <= 6000
            if simple { candidates.append(index) } else { singles.append(index) }
        }
        if #available(macOS 15.0, *), !candidates.isEmpty {
            autoreleasepool {
                guard let ane = activeANE, !failedPrediction else { return }
                var pureTextIdx: [Int] = []
                var pureTextIds: [[Int]] = []
                var remaining: [Int] = []
                for idx in candidates {
                    let inp = items[idx][0]
                    if inp.parts.allSatisfy({ $0.type == "text" && $0.text != nil }) {
                        do {
                            var prompt = Prompt(runtime: self, prefix: inp.query ? "task: search result | query: " : "title: none | text: ")
                            for part in inp.parts { prompt.text(part.text ?? "") }
                            let ids = try prompt.ids()
                            if let name = textBucket(ids.count), permitted(name) {
                                pureTextIdx.append(idx)
                                pureTextIds.append(ids)
                                continue
                            }
                        } catch {}
                    }
                    remaining.append(idx)
                }
                if !pureTextIdx.isEmpty {
                    if let aneVecs = try? ane.embedTextBatch(pureTextIds), aneVecs.count == pureTextIdx.count {
                        var ran = 0
                        for (pos, idx) in pureTextIdx.enumerated() {
                            if let vec = aneVecs[pos], vec.count == 768 {
                                results[idx] = Result { try finish(vec, weight: items[idx][0].weight, dimensions: dimensions) }
                                tokens += pureTextIds[pos].count; windows += 1; ran += 1
                            } else {
                                failedPrediction = true
                                remaining.append(idx)
                            }
                        }
                        if ran > 0 { groups += 1 }
                    } else {
                        failedPrediction = true
                        remaining.append(contentsOf: pureTextIdx)
                    }
                }
                var gpuCandidates: [Int] = []
                for idx in remaining {
                    if !failedPrediction, let (vec, count) = try? tryEmbedSingleANE(items[idx][0], ane: ane), vec.count == 768 {
                        results[idx] = Result { try finish(vec, weight: items[idx][0].weight, dimensions: dimensions) }
                        tokens += count; windows += 1; groups += 1
                    } else {
                        gpuCandidates.append(idx)
                    }
                }
                candidates = gpuCandidates
            }
        }
        for index in singles { alone(index) }
        // No ANE borrow or Core ML outputs survive into prepare, including failed
        // or oversized rows. No attempt to restore ANE while a pipeline is live.
        if !candidates.isEmpty {
            try requireGPU()
            if !fast.batch {
                for index in candidates { alone(index) }
                candidates.removeAll()
            }
        }
        var prepared: [Int: Prepared] = [:]
        if candidates.count > 1 {
            do {
                for (index, value) in zip(candidates, try prepare(candidates.map { items[$0][0] })) { prepared[index] = value }
            } catch {
                prepared = [:]   // One bad item: every candidate runs alone and reports its own error.
            }
        }
        for index in candidates where prepared[index] == nil { alone(index) }
        // Length groups: sorted, at most `shape.rows` rows (8), longest <= 1.25 x shortest + 16, <= `shape.tokens`
        // padded tokens (8192).
        let ordered = prepared.keys.sorted { prepared[$0]!.ids.count < prepared[$1]!.ids.count }
        var group: [Int] = []
        func store(_ members: [Int], _ vectors: [[Float]]) {
            for (index, vector) in zip(members, vectors) {
                results[index] = Result { try finish(vector, weight: items[index][0].weight, dimensions: dimensions) }
                tokens += prepared[index]!.ids.count; windows += 1
            }
            groups += 1
        }
        // Pipelined (`shape.pipelined`, after this process's batch-1 check): a group is queued on the GPU before the
        // previous one is read back, so the host builds the next graph while the GPU runs. Same kernels and shapes as
        // reading each group at once: the vectors are the same.
        var pending: (members: [Int], output: MLXArray)? = nil
        func drain() {
            guard let (members, output) = pending else { return }
            pending = nil
            do { store(members, try readVectors(output, rows: members.count)) }
            catch { for index in members { alone(index) } }
        }
        func flush() {
            defer { group = [] }
            guard !group.isEmpty else { return }
            if shape.pipelined && batchChecked && (!fusedTrunk || fusedChecked) && group.count > 1, let output = trunkOutput(group.map { prepared[$0]! }) {
                asyncEval(output)
                drain()
                pending = (group, output)
                return
            }
            drain()
            do { store(group, try trunkVectors(group.map { prepared[$0]! })) }
            catch { for index in group { alone(index) } }
        }
        let ratioLimit = shape.rows >= 32 ? 1.15 : 1.25
        let slackTokens = shape.rows >= 32 ? 8.0 : 16.0
        for index in ordered {
            let length = prepared[index]!.ids.count
            if let first = group.first {
                let shortest = prepared[first]!.ids.count
                if group.count >= shape.rows || Double(length) > Double(shortest) * ratioLimit + slackTokens || (group.count + 1) * length > shape.tokens { flush() }
            }
            group.append(index)
        }
        flush()
        drain()
        try admit(force: true)
        return (results.map { $0 ?? .failure(WorkerError.invalid("missing result")) },
                Stats(seconds: ProcessInfo.processInfo.systemUptime - start, tokens: tokens, windows: windows, groups: groups))
    }

    /// Upper estimate of an input's prompt length without encoding it (text ~1 token per 2 bytes,
    /// audio 25 tokens/s, images 282, video frames 142); longer inputs run alone.
    func estimatedTokens(_ input: Input) -> Int {
        input.parts.reduce(2) { total, part in
            switch part.type {
            case "text": return total + (part.text?.utf8.count ?? 0) / 2 + 1
            case "audio":
                return total + (((try? audioSampleCount(part)) ?? 0) + 639) / 640 + 2
            case "image": return total + 282
            case "video": return total + (part.frames?.count ?? 0) * 142
            default: return total + 8192
            }
        }
    }

    /// Unit vector of one pooled trunk output, as `embed` builds it for a one-window input.
    func finish(_ value: [Float], weight: Float, dimensions: Int) throws -> [Float] {
        var vector = Array(value.prefix(dimensions)).map { $0 * weight }
        let norm = sqrt(vector.reduce(Float(0)) { $0 + $1 * $1 })
        guard vector.allSatisfy(\.isFinite), norm.isFinite, norm > 0 else { throw WorkerError.invalid("nonfinite or zero embedding") }
        vector = vector.map { $0 / norm }
        return vector
    }

    /// Several prepared rows in one padded trunk call (pad id 0, masked in attention and pooling), not evaluated (nil
    /// without the native trunk).
    func trunkOutput(_ rows: [Prepared]) -> MLXArray? {
        guard let trunk else { return nil }
        usedGPU = true
        let longest = rows.map(\.ids.count).max()!
        var ids = [Int32](repeating: 0, count: rows.count * longest), valid = [Int32](repeating: 0, count: rows.count * longest)
        for (row, prepared) in rows.enumerated() {
            for (column, id) in prepared.ids.enumerated() { ids[row * longest + column] = Int32(id); valid[row * longest + column] = 1 }
        }
        let soft = rows.flatMap(\.soft)
        return trunk(ids: MLXArray(ids, [rows.count, longest]), valid: MLXArray(valid, [rows.count, longest]),
                     soft: soft.isEmpty ? nil : concatenated(soft, axis: 0), fast: fast,
                     fusedBulk: fusedTrunk)
    }
    /// A trunk output's rows as vectors; a non-finite or zero row throws.
    func readVectors(_ output: MLXArray, rows: Int) throws -> [[Float]] {
        eval(output)
        let flat = output.asArray(Float.self)
        guard flat.count == rows * 768 else { throw WorkerError.invalid("unexpected batch geometry") }
        let vectors = (0..<rows).map { Array(flat[($0 * 768)..<(($0 + 1) * 768)]) }
        for values in vectors {
            guard values.allSatisfy(\.isFinite), values.contains(where: { $0 != 0 }) else { throw WorkerError.invalid("nonfinite or zero embedding") }
        }
        return vectors
    }
    func trunkVectors(_ rows: [Prepared]) throws -> [[Float]] {
        if rows.count == 1 { return [try trunkVector(rows[0])] }
        guard let output = trunkOutput(rows) else { return try rows.map { try trunkVector($0) } }
        let vectors = try readVectors(output, rows: rows.count)
        // Runtime parity, once per process: the first row again at B=1.
        let fused = fusedTrunk && rows.count * (rows.map { $0.ids.count }.max() ?? 0) > 256
        if !batchChecked || (fused && !fusedChecked) {
            let single = try trunkVector(rows[0])
            let similarity = Gate.cosine(single, vectors[0])
            if !EmbeddingCapabilities.passesParity(Double(similarity)) {
                fusedTrunk = false
                fast.batch = false
                Gate.recordRuntimeFailure(["batch"], reason: String(format: "B=1 cosine %.5f", similarity))
                return try rows.map { try trunkVector($0) }
            }
            batchChecked = true
            if fused { fusedChecked = true }
        }
        return vectors
    }

    func forward(_ input: Input) throws -> ([Float], Int) {
        if #available(macOS 15.0, *), residency.current == .ane, !failedPrediction {
            let result = autoreleasepool { () -> ([Float], Int)? in
                guard let ane = activeANE else { return nil }
                return try? tryEmbedSingleANE(input, ane: ane)
            }
            if let result, result.0.count == 768 { return result }
        }
        let prepared = try prepare([input])[0]
        return (try trunkVector(prepared), prepared.ids.count)
    }

    func embed(_ inputs: [Input], dimensions: Int) throws -> ([Float], Stats) {
        guard [128,256,512,768].contains(dimensions), !inputs.isEmpty, inputs.count <= 256 else { throw WorkerError.invalid("invalid embedding geometry") }
        try admit()
        Profile.start()
        let start = ProcessInfo.processInfo.systemUptime
        var vector = [Float](repeating: 0, count: 768), tokens = 0, count = 0
        for item in inputs {
            guard item.weight.isFinite else { throw WorkerError.invalid("nonfinite input weight") }
            for part in item.parts where part.type == "text" {
                guard let text = part.text, !["<|image|>", "<|audio|>", "<|video|>"].contains(where: text.contains) else {
                    throw WorkerError.invalid("literal model media token in text")
                }
            }
            var values: [([Float], Int)] = []
            // Preserve the ordinary fused path; use windows only for actual overflow.
            // Rust flushes PCM after a callback crosses 120 seconds, so a valid
            // part can slightly exceed that soft threshold. Long legacy inputs
            // must window BEFORE running every audio encoder twice.
            var audioLowerBound = 0
            if item.parts.count > 3 {
                for part in item.parts where part.type == "audio" {
                    let frames = max(0, (try audioSampleCount(part) + 160 - 321) / 160 + 1)
                    audioLowerBound += (frames + 3) / 4 + 2
                }
            }
            do {
                if audioLowerBound > 8192 { throw WorkerError.invalid("context overflow") }
                values = [try forward(item)]
            }
            catch WorkerError.invalid(let message) where message == "context overflow" {
                for group in try windows(item) { values.append(try forward(group)) }
            }
            let total = values.reduce(0) { $0 + $1.1 }
            guard total > 0 else { throw WorkerError.invalid("empty input") }
            for (value, length) in values {
                let weight = item.weight * Float(length) / Float(total)
                for i in 0..<768 { vector[i] += value[i] * weight }
                tokens += length; count += 1
            }
        }
        vector = Array(vector.prefix(dimensions))
        let norm = sqrt(vector.reduce(Float(0)) { $0 + $1 * $1 })
        guard vector.allSatisfy(\.isFinite), norm.isFinite, norm > 0 else { throw WorkerError.invalid("nonfinite or zero embedding") }
        vector = vector.map { $0 / norm }
        try admit(force: true)
        Profile.mark("finish"); Profile.flush()
        return (vector, Stats(seconds: ProcessInfo.processInfo.systemUptime - start, tokens: tokens, windows: count))
    }
}

/// The framed request stream on stdin: a JSON header line, then the bytes of the blobs it lists (`Request.blobs`), back
/// to back. Requests without blobs are the old JSONL lines. Its own buffer over fd 0, so it can tell whether the next
/// request is already waiting (`waitReadable`), which decides when a burst ends.
final class StdinReader {
    static let maxBlobBytes = 256 << 20
    private var buffer = [UInt8]()
    private var start = 0
    private var eof = false
    var buffered: Int { buffer.count - start }
    /// Reads what fd 0 has (blocking for at least one byte); false at end of input.
    private func fill() throws -> Bool {
        if eof { return false }
        if start > 0 && start == buffer.count { buffer.removeAll(keepingCapacity: true); start = 0 }
        var chunk = [UInt8](repeating: 0, count: 1 << 20)
        while true {
            let n = chunk.withUnsafeMutableBytes { read(0, $0.baseAddress, $0.count) }
            if n > 0 { buffer.append(contentsOf: chunk[0..<n]); return true }
            if n == 0 { eof = true; return false }
            if errno == EINTR { continue }
            throw WorkerError.invalid("stdin read failed")
        }
    }
    /// True when a request byte is buffered or arrives within `seconds`.
    func waitReadable(_ seconds: Double) -> Bool {
        if buffered > 0 || eof { return true }
        var descriptor = pollfd(fd: 0, events: Int16(POLLIN), revents: 0)
        let deadline = ProcessInfo.processInfo.systemUptime + seconds
        while true {
            let left = max(0, Int32((deadline - ProcessInfo.processInfo.systemUptime) * 1000))
            let ready = poll(&descriptor, 1, left)
            if ready >= 0 || errno != EINTR { return ready != 0 }
        }
    }
    /// One header line without its newline; nil at end of input.
    func line(limit: Int = 1024 * 1024) throws -> Data? {
        // Bytes after `start` already searched (relative: `fill` may move the buffer).
        var scanned = 0
        while true {
            if let newline = buffer[(start + scanned)...].firstIndex(of: 10) {
                guard newline - start <= limit else { throw WorkerError.invalid("request exceeds protocol bound") }
                let data = Data(buffer[start..<newline]); start = newline + 1
                return data
            }
            scanned = buffered
            guard buffered <= limit else { throw WorkerError.invalid("request exceeds protocol bound") }
            if try !fill() {
                guard buffered > 0 else { return nil }
                let data = Data(buffer[start...]); start = buffer.count
                return data
            }
        }
    }
    /// Exactly `count` bytes.
    func bytes(_ count: Int) throws -> Data {
        while buffered < count { guard try fill() else { throw WorkerError.invalid("media blob truncated") } }
        let data = Data(buffer[start..<(start + count)]); start += count
        return data
    }
    /// Discards exactly `count` bytes without keeping them.
    func skip(_ count: Int) throws {
        var left = count
        while left > 0 {
            if buffered == 0 { guard try fill() else { throw WorkerError.invalid("media blob truncated") } }
            let n = min(left, buffered); start += n; left -= n
        }
    }
    /// Between bursts: a large request leaves its peak capacity (up to `maxBlobBytes` and a megabyte) behind otherwise.
    func release() {
        if buffered == 0 { buffer = []; start = 0 }
    }
    /// The blobs a header announces. Read even when the rest of the request is invalid, so the stream stays framed;
    /// blobs over the bound are read and dropped before the request is refused, for the same reason.
    func blobs(_ header: Data) throws -> [Data] {
        guard let lengths = (try? JSONDecoder().decode(Framing.self, from: header))?.blobs, !lengths.isEmpty else { return [] }
        guard lengths.allSatisfy({ $0 >= 0 }) else { throw WorkerError.invalid("media blob length is negative") }
        let total = lengths.reduce(0) { $0 > Int.max - $1 ? Int.max : $0 + $1 }
        guard total <= Self.maxBlobBytes else {
            try skip(total)
            throw WorkerError.invalid("media blobs exceed protocol bound")
        }
        return try lengths.map { try bytes($0) }
    }
}

/// FNV-1a 64 of some bytes (`--echo-frames`; Rust's test computes the same).
func fnv1a(_ data: Data) -> String {
    var hash: UInt64 = 0xcbf29ce484222325
    for byte in data { hash = (hash ^ UInt64(byte)) &* 0x100000001b3 }
    return String(format: "%016llx", hash)
}

@main struct Worker {
    /// The one reader of stdin in this process (rerank mode reads its JSONL requests through `line`).
    static let stdinReader = StdinReader()
    static func line(limit: Int = 1024 * 1024) throws -> Data? { try stdinReader.line(limit: limit) }
    static func main() async {
        do {
            // No weights, no GPU work: the cache policy as MLX reports it back (the default test checks it).
            if CommandLine.arguments.count == 2 && CommandLine.arguments[1] == "--cache-policy" {
                let free = try MemoryState.current().free
                Memory.cacheLimit = CachePolicy.current.limit(free: free)
                print("{\"cache_limit_bytes\":\(Memory.cacheLimit),\"clears\":\(CachePolicy.current != .legacy)}")
                return
            }
            // Qwen3-Reranker server (Rerank.swift); the embedding paths below are untouched.
            if CommandLine.arguments.count == 3 && CommandLine.arguments[1] == "--rerank" {
                await Rerank.main(directory: URL(fileURLWithPath: CommandLine.arguments[2]))
                return
            }
            if CommandLine.arguments.count == 4 && CommandLine.arguments[1] == "--rerank-self-test" {
                try await RerankGate.selfTest(
                    directory: URL(fileURLWithPath: CommandLine.arguments[2]),
                    pathName: CommandLine.arguments[3])
                return
            }
            // No weights, no GPU work: reads framed requests and answers what it parsed (parts, sizes, checksums), so
            // the default Rust suite can check the framing against this reader.
            if CommandLine.arguments.count == 2 && CommandLine.arguments[1] == "--echo-frames" {
                let reader = stdinReader
                while let header = try reader.line() {
                    var reply: [String: Any] = [:]
                    do {
                        let blobs = try reader.blobs(header)
                        let request = try JSONDecoder().decode(Request.self, from: header)
                        reply["id"] = request.id
                        let echo = EchoParts(blobs: blobs)
                        let items = request.items ?? [request.inputs ?? []]
                        reply["items"] = try items.map { inputs in try inputs.map { input in try input.parts.map { try echo.describe($0) } } }
                    } catch { reply["error"] = error.localizedDescription }
                    var output = try JSONSerialization.data(withJSONObject: reply, options: [.sortedKeys]); output.append(10)
                    try FileHandle.standardOutput.write(contentsOf: output)
                }
                return
            }
            // Lab: the float tensor the in-memory pixel path feeds the vision tower (`--dump-image` is the file path's).
            if CommandLine.arguments.count == 6 && CommandLine.arguments[1] == "--dump-pixels" {
                let data = try Data(contentsOf: URL(fileURLWithPath: CommandLine.arguments[2]))
                let (pixels, height, width) = try Media.imagePixels(.pixels(data, width: Int(CommandLine.arguments[3]) ?? 0,
                    height: Int(CommandLine.arguments[4]) ?? 0), budget: 280)
                try pixels.withUnsafeBytes { Data($0) }.write(to: URL(fileURLWithPath: CommandLine.arguments[5]))
                print("1,3,\(height),\(width)"); return
            }
            if CommandLine.arguments.count == 3 && CommandLine.arguments[1] == "--tokenize" {
                let tokenizer = try await AutoTokenizer.from(modelFolder: URL(fileURLWithPath: CommandLine.arguments[2]))
                let reader = stdinReader
                while let data = try reader.line() {
                    let text = try JSONDecoder().decode(String.self, from: data)
                    let ids = tokenizer.encode(text: text, addSpecialTokens: true)
                    var output = try JSONEncoder().encode(ids); output.append(10)
                    try FileHandle.standardOutput.write(contentsOf: output)
                }
                return
            }
            // Lab-only tensor capture, to verify preprocessing against the frozen
            // official processor independently of model arithmetic.
            if CommandLine.arguments.count == 5 && CommandLine.arguments[1] == "--dump-image" {
                let tensor = try Media.image(CommandLine.arguments[2], budget: Int(CommandLine.arguments[3]) ?? 280)
                eval(tensor)
                let values = tensor.asArray(Float.self)
                let bytes = values.withUnsafeBytes { Data($0) }
                try bytes.write(to: URL(fileURLWithPath: CommandLine.arguments[4]))
                print(tensor.shape.map(String.init).joined(separator: ",")); return
            }
            if CommandLine.arguments.count == 4 && CommandLine.arguments[1] == "--self-test" {
                let directory = URL(fileURLWithPath: CommandLine.arguments[2])
                let tokenizer = try await AutoTokenizer.from(modelFolder: directory)
                let runtime = try Runtime(directory: directory, tokenizer: tokenizer)
                try runtime.requireGPU(selfTest: true)
                try Gate.selfTest(runtime: runtime, parts: CommandLine.arguments[3].split(separator: ",").map(String.init))
                return
            }
            guard CommandLine.arguments.count == 2 else { throw WorkerError.invalid("weights directory required") }
            let directory = URL(fileURLWithPath: CommandLine.arguments[1])
            // The pinned MLX allocator requires Metal even for CPU streams. Fail before MLX initialization
            // on headless guests so the host can retain and retry the queue.
            guard MTLCreateSystemDefaultDevice() != nil else {
                ANEConversion.invalidate(weightsDirectory: directory)
                throw WorkerError.invalid("embedding paused: Metal unavailable")
            }
            let tokenizer = try await AutoTokenizer.from(modelFolder: directory)
            let runtime = try Runtime(directory: directory, tokenizer: tokenizer)
            if ProcessInfo.processInfo.environment["HEIMDALL_EMBED_BACKEND"] == "ane" {
                try runtime.setBackend("ane")
            }
            let lab = ProcessInfo.processInfo.environment["HEIMDALL_EMBED_LAB"] == "1"
            // Mixed precision was measured and rejected (3 Nov): serving stays BF16. The spec is lab-only.
            if lab, let spec = ProcessInfo.processInfo.environment["HEIMDALL_EMBED_QUANT"], !spec.isEmpty {
                try runtime.requireGPU()
                try runtime.applyQuant(Runtime.parseQuant(spec))
            }
            let reader = stdinReader
            while true {
                // A burst ends when no request arrives for `idleSeconds`: the MLX cache goes back to the system.
                if !reader.waitReadable(CachePolicy.idleSeconds) {
                    if runtime.gpuResident { CachePolicy.current.release() }
                    reader.release()
                }
                guard let data = try reader.line() else { break }
                autoreleasepool {
                    var reply = Reply(id: nil)
                    do {
                        // Blobs first: the stream stays framed even if the header is otherwise invalid.
                        runtime.blobs = []
                        let blobs = try reader.blobs(data)
                        let request = try JSONDecoder().decode(Request.self, from: data)
                        reply = Reply(id: request.id)
                        runtime.blobs = blobs
                        runtime.usedGPU = false
                        switch request.op {
                        case "usage":
                            reply.usage = Usage.current(); reply.fast = runtime.fast.enabled; reply.runtime = runtimeVersion
                            reply.backend = runtime.gpuResident ? "gpu" : runtime.backendMode
                            reply.fused_checked = runtime.fusedTrunk && runtime.fusedChecked
                            if runtime.mlxInitialized {
                                reply.mlx = ["active": Memory.activeMemory, "cache": Memory.cacheMemory, "peak": Memory.peakMemory]
                            }
                        case "mode":
                            try runtime.admit(force: true)
                            let wasFused = runtime.fusedTrunk
                            runtime.throughput = runtime.throughput.applying(request)
                            if let mb = request.cache_mb {
                                CachePolicy.override = .capped(max(0, min(mb, 4096)) << 20)
                                runtime.cacheLimit = CachePolicy.current.limit(free: 0)
                            } else if request.bulk == true {
                                CachePolicy.override = .capped(2048 << 20)
                                runtime.cacheLimit = CachePolicy.current.limit(free: 0)
                            }
                            if runtime.gpuResident { Memory.cacheLimit = runtime.cacheLimit }
                            if let backend = request.backend {
                                try runtime.setBackend(backend)
                            } else if request.bulk == true {
                                try runtime.setBackend("gpu")
                            }
                            runtime.bulkRequested = request.bulk == true && request.fused_trunk != false
                            runtime.fusedTrunk = runtime.bulkRequested && runtime.fast.batch
                            if wasFused != runtime.fusedTrunk { runtime.batchChecked = false }
                            reply.throughput = runtime.throughput; reply.cache_limit_bytes = runtime.cacheLimit
                            reply.backend = runtime.backendMode
                        case "trim":
                            // Idle: weights stay resident, scratch buffers and window plans go.
                            if runtime.gpuResident {
                                WindowPlan.shared.clear()
                                runtime.compiledVision = nil
                                Memory.clearCache()
                            }
                            reply.usage = Usage.current()
                        case "batch":
                            guard let items = request.items else { throw WorkerError.invalid("missing items") }
                            try runtime.beginEmbedding()
                            let (results, stats) = try runtime.guarded { try runtime.embedBatch(items, dimensions: request.dimensions ?? 768) }
                            reply.vectors = results.map { try? $0.get() }
                            reply.errors = results.map { result in
                                if case .failure(let error) = result { return error.localizedDescription }
                                return nil
                            }
                            reply.stats = stats
                            reply.backend = runtime.usedGPU ? "gpu" : runtime.backendMode
                            reply.model_id = modelID; reply.model_version = modelVersion; reply.runtime = runtimeVersion
                            reply.usage = Usage.current()
                        case "lab" where lab:
                            try runtime.requireGPU()
                            if let spec = request.quant { reply.quant_bytes = try runtime.applyQuant(Runtime.parseQuant(spec)); runtime.compiledVision = nil }
                            if let parts = request.fast {
                                var fast = Fast()
                                for name in parts.split(separator: ",").map(String.init) where Fast.names.contains(name) { fast[name] = true }
                                runtime.fast = fast
                            }
                            Memory.clearCache()
                            Memory.peakMemory = 0
                            reply.fast = runtime.fast.enabled; reply.usage = Usage.current()
                        case nil:
                            try runtime.beginEmbedding()
                            let (vector, stats) = try runtime.guarded { try runtime.embed(request.inputs ?? [], dimensions: request.dimensions ?? 768) }
                            reply.vector = vector; reply.stats = stats
                            reply.backend = runtime.usedGPU ? "gpu" : runtime.backendMode
                            reply.model_id = modelID; reply.model_version = modelVersion; reply.runtime = runtimeVersion
                            reply.usage = Usage.current()
                        default: throw WorkerError.invalid("unsupported op")
                        }
                    } catch { reply.error = error.localizedDescription }
                    runtime.blobs = []
                    do {
                        var output = try JSONEncoder().encode(reply); output.append(10)
                        try FileHandle.standardOutput.write(contentsOf: output)
                    } catch { fputs("embedding reply failed\n", stderr) }
                }
                // The cache is released at the top of the loop once the burst has ended (after the pool has
                // released the request's arrays, so their buffers are in the cache by then).
            }
        } catch {
            fputs("EmbeddingGemma 2: \(error.localizedDescription)\n", stderr)
            // 75 (EX_TEMPFAIL): too little free memory to load; the host says "paused for low memory", not "crashed".
            exit(error.localizedDescription.hasPrefix("embedding admission needs") ? 75 : 1)
        }
    }
}

/// `--echo-frames`: what the serving path would read from each part, without weights.
struct EchoParts {
    let blobs: [Data]
    func describe(_ part: Part) throws -> [String: Any] {
        var out: [String: Any] = ["type": part.type]
        guard let index = part.blob else {
            if let path = part.path { out["path"] = path }
            if let text = part.text { out["text"] = text }
            return out
        }
        guard index >= 0, index < blobs.count else { throw WorkerError.invalid("missing media blob") }
        let data = blobs[index]
        out["blob"] = index; out["bytes"] = data.count; out["fnv1a"] = fnv1a(data)
        switch part.type {
        case "audio": out["samples"] = try Media.samples(data: data).count
        case "image" where part.width != nil:
            let (pixels, height, width) = try Media.imagePixels(.pixels(data, width: part.width ?? 0, height: part.height ?? 0), budget: 280)
            out["width"] = width; out["height"] = height; out["floats"] = pixels.count
        default: break
        }
        return out
    }
}
