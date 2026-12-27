import Foundation
import MLX
import MLXNN
import Tokenizers

/// `heimdall-embedding-worker --rerank <model dir>`: Qwen3-Reranker-0.6B scoring over JSON lines.
/// Method is the lab reference's (lab/reranker-2026-11-13/qwen_reranker.py): Qwen's yes/no prompt, the
/// system + instruction + query prefix computed once per request and its keys/values shared by every document batch,
/// documents as " " + text cut to `max_doc_tokens` then the suffix, length-sorted right-padded batches, score =
/// softmax over the final position's [no, yes] rows of the tied embedding, probability of yes.
///
/// Two-tier execution with crash-isolated startup self-test (`RerankGate`):
///   1. `nax-w8a16` (M5+ fast path): Metal 4 NAX `matmul2d<bfloat, int8_t> -> float` (64x64 tile, per-channel symmetric
///      INT8 weights, BF16 activations) + MLX INT8-g64 `embed_tokens` + exact BF16 2-row yes/no head (~579 MB active RAM).
///   2. `int8-g64` (M1-M4 compatible path): stock MLX affine 8-bit group-64 `quantizedMM` + INT8-g64 `embed_tokens` +
///      exact BF16 2-row yes/no head (~604 MB active RAM).
///   3. `bf16` (safe mode / fallback): stock BF16 MLX `matmul` everywhere (~1,136 MB active RAM).
/// Weights are only ever quantized down from the loaded BF16 checkpoint; nothing quantized is upcast back to BF16.
enum Rerank {
    static let modelID = "Qwen/Qwen3-Reranker-0.6B"
    static let prefix = "<|im_start|>system\nJudge whether the Document meets the requirements based on the Query and the Instruct "
        + "provided. Note that the answer can only be \"yes\" or \"no\".<|im_end|>\n<|im_start|>user\n"
    static let suffix = "<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
    static let instruct = "Given a search query about past conversations, retrieve the transcript lines that answer it"
    static let maxDocuments = 500
    /// Rows per document batch. Measured 13 Nov (Mac in use, informational): see README "Rerank mode".
    static let defaultBatch = 32
    static let defaultMaxDocTokens = 256

    static func modelVersion(for path: RerankPath) -> String {
        switch path {
        case .naxW8A16: return "e61197ed:nax-w8a16:rerank-v2"
        case .int8: return "e61197ed:int8-g64:rerank-v2"
        case .bf16: return "e61197ed:bf16:rerank-v1"
        }
    }

    struct Request: Codable {
        let id: UInt64
        var op: String? = nil
        var query: String? = nil
        var documents: [String]? = nil
        var max_doc_tokens: Int? = nil
        var instruction: String? = nil
        var batch: Int? = nil
    }
    struct Stats: Codable {
        let seconds: Double
        let load_seconds: Double
        let tokens: Int
        let peak_bytes: Int
        let active_bytes: Int
        let batch: Int
    }
    struct Reply: Codable {
        let id: UInt64?
        var error: String? = nil
        var model_id: String? = nil
        var model_version: String? = nil
        var path: String? = nil
        var scores: [Float]? = nil
        var stats: Stats? = nil
        var usage: Usage? = nil
        var mlx: [String: Int]? = nil
    }

    static func main(directory: URL) async {
        let activePath = RerankGate.resolve(directory: directory)
        let model: Qwen3Reranker
        do {
            let start = ProcessInfo.processInfo.systemUptime
            model = try await Qwen3Reranker(directory: directory, path: activePath)
            fputs("rerank: loaded [\(activePath.rawValue)] in \(String(format: "%.2f", ProcessInfo.processInfo.systemUptime - start)) s\n", stderr)
        } catch RerankError.paused(let message) {
            fputs("rerank paused: \(message)\n", stderr); exit(75)
        } catch {
            fputs("Qwen3-Reranker: \(error.localizedDescription)\n", stderr); exit(1)
        }
        let version = modelVersion(for: activePath)
        do {
            while let data = try Worker.line(limit: 16 << 20) {
                autoreleasepool {
                    var reply = Reply(id: (try? JSONDecoder().decode(IDOnly.self, from: data))?.id)
                    do {
                        let request = try JSONDecoder().decode(Request.self, from: data)
                        switch request.op {
                        case "usage":
                            reply.usage = Usage.current()
                            reply.path = activePath.rawValue
                            reply.mlx = ["active": Memory.activeMemory, "cache": Memory.cacheMemory, "peak": Memory.peakMemory]
                        case nil:
                            try model.admit()
                            do {
                                reply.scores = try model.score(request, stats: &reply.stats)
                            } catch WorkerError.invalid(let message) where message == "nonfinite rerank score" && activePath != .bf16 {
                                RerankGate.recordRuntimeFailure(activePath, directory: directory, reason: message)
                                throw WorkerError.invalid(message)
                            }
                            reply.model_id = modelID
                            reply.model_version = version
                            reply.path = activePath.rawValue
                        default: throw WorkerError.invalid("unsupported op")
                        }
                    } catch RerankError.paused(let message) {
                        reply.error = "rerank paused: \(message)"
                    } catch { reply.error = error.localizedDescription }
                    do {
                        var output = try JSONEncoder().encode(reply); output.append(10)
                        try FileHandle.standardOutput.write(contentsOf: output)
                    } catch { fputs("rerank reply failed\n", stderr) }
                }
                Memory.clearCache()
            }
        } catch { fputs("rerank: \(error.localizedDescription)\n", stderr); exit(1) }
    }
    struct IDOnly: Codable { let id: UInt64 }
}

enum RerankError: Error { case paused(String) }

enum RerankPath: String, Codable, Equatable {
    case naxW8A16 = "nax-w8a16"
    case int8 = "int8-g64"
    case bf16 = "bf16"
}

/// Crash-isolated startup self-test and cached verdict for Qwen3-Reranker-0.6B (mirrors `Gate.swift`).
///
/// On the first start for a (GPU, macOS build, helper binary, model dir) key, the helper spawns itself with
/// `--rerank-self-test <model dir> <path>` for each candidate tier in preference order (`nax-w8a16` on M5+, then
/// `int8-g64`, then `bf16`). A Metal compile error or abort kills only the child; the parent falls through to the
/// next tier and caches the verdict in `$HEIMDALL_RERANK_STATE/rerank-gate.json`.
enum RerankGate {
    static let version = 1
    static let revision = "nax-w8a16-64x64-v1"

    struct Verdict: Codable {
        var key: String
        var selected: String
        var results: [String: Bool]
        var notes: [String: String]
        var complete = true
    }

    static var environment: [String: String] { ProcessInfo.processInfo.environment }

    static var stateFile: URL? {
        guard let path = environment["HEIMDALL_RERANK_STATE"], !path.isEmpty else { return nil }
        return URL(fileURLWithPath: path).appendingPathComponent("rerank-gate.json")
    }

    static func key(directory: URL) -> String {
        let binary = URL(fileURLWithPath: CommandLine.arguments[0]).resolvingSymlinksInPath()
        let attributes = (try? FileManager.default.attributesOfItem(atPath: binary.path)) ?? [:]
        let size = (attributes[.size] as? NSNumber)?.intValue ?? 0
        let modified = (attributes[.modificationDate] as? Date)?.timeIntervalSince1970 ?? 0
        return ["v\(version)", GPU.deviceInfo().architecture, Gate.osBuild(), "\(size)", String(format: "%.0f", modified),
                revision, directory.standardizedFileURL.path, environment["HEIMDALL_RERANK_MODE"] ?? ""].joined(separator: "|")
    }

    /// Ordered candidate tiers for this Mac before self-testing.
    static func candidates() -> [RerankPath] {
        if let override = environment["HEIMDALL_RERANK_MODE"], !override.isEmpty {
            switch override {
            case "bf16": return [.bf16]
            case "int8_g64", "int8-g64": return [.int8, .bf16]
            case "nax_w8a16", "nax-w8a16":
                return SmallMGEMM.tensorOpsAvailable ? [.naxW8A16, .int8, .bf16] : [.int8, .bf16]
            default: break
            }
        }
        return SmallMGEMM.tensorOpsAvailable ? [.naxW8A16, .int8, .bf16] : [.int8, .bf16]
    }

    /// Resolves the active path for this process using the cached verdict or a crash-isolated child self-test.
    static func resolve(directory: URL) -> RerankPath {
        if environment["HEIMDALL_RERANK_SAFE"] == "1" {
            fputs("Qwen3-Reranker: safe mode, using plain BF16 MLX\n", stderr)
            return .bf16
        }
        let wanted = candidates()
        let cacheKey = key(directory: directory)
        if let file = stateFile, let data = try? Data(contentsOf: file),
           let verdict = try? JSONDecoder().decode(Verdict.self, from: data),
           verdict.key == cacheKey, verdict.complete,
           let selected = RerankPath(rawValue: verdict.selected),
           wanted.contains(selected) {
            return selected
        }
        let verdict = probe(directory: directory, candidates: wanted, key: cacheKey)
        if verdict.complete { save(verdict) }
        return RerankPath(rawValue: verdict.selected) ?? .bf16
    }

    static func save(_ verdict: Verdict) {
        guard let file = stateFile, let data = try? JSONEncoder().encode(verdict) else { return }
        try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true,
                                                 attributes: [.posixPermissions: 0o700])
        try? data.write(to: file, options: .atomic)
    }

    static func recordRuntimeFailure(_ path: RerankPath, directory: URL, reason: String) {
        let cacheKey = key(directory: directory)
        let fallback: RerankPath = (path == .naxW8A16) ? .int8 : .bf16
        var verdict: Verdict
        if let file = stateFile, let data = try? Data(contentsOf: file),
           let existing = try? JSONDecoder().decode(Verdict.self, from: data),
           existing.key == cacheKey {
            verdict = existing
        } else {
            verdict = Verdict(key: cacheKey, selected: fallback.rawValue, results: [:], notes: [:])
        }
        verdict.results[path.rawValue] = false
        verdict.notes[path.rawValue] = "runtime: \(reason)"
        verdict.selected = fallback.rawValue
        save(verdict)
        fputs("Qwen3-Reranker: \(path.rawValue) disabled after runtime check (\(reason)); next start uses \(fallback.rawValue)\n", stderr)
    }

    /// Tests candidates in preference order in isolated child processes, stopping at the first verified tier.
    static func probe(directory: URL, candidates: [RerankPath], key: String) -> Verdict {
        var verdict = Verdict(key: key, selected: RerankPath.bf16.rawValue, results: [:], notes: [:])
        let started = Date()
        for candidate in candidates {
            let (ok, note, tempFail) = runChild(directory: directory, path: candidate)
            verdict.results[candidate.rawValue] = ok
            if !note.isEmpty { verdict.notes[candidate.rawValue] = note }
            if ok {
                verdict.selected = candidate.rawValue
                fputs("Qwen3-Reranker self-test (\(String(format: "%.2f", Date().timeIntervalSince(started))) s): selected \(candidate.rawValue)\n", stderr)
                return verdict
            }
            if tempFail {
                // Low-memory refusal during self-test says nothing about the tier: don't cache a failure verdict.
                verdict.complete = false
                verdict.selected = RerankPath.bf16.rawValue
                fputs("Qwen3-Reranker self-test paused (\(note)); running BF16 without caching verdict\n", stderr)
                return verdict
            }
            fputs("Qwen3-Reranker self-test: \(candidate.rawValue) failed (\(note)), trying fallback\n", stderr)
        }
        fputs("Qwen3-Reranker self-test (\(String(format: "%.2f", Date().timeIntervalSince(started))) s): all fast tiers failed, falling back to bf16\n", stderr)
        return verdict
    }

    static func runChild(directory: URL, path: RerankPath) -> (ok: Bool, note: String, tempFail: Bool) {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: CommandLine.arguments[0])
        process.arguments = ["--rerank-self-test", directory.path, path.rawValue]
        var env = Self.environment
        env.removeValue(forKey: "HEIMDALL_RERANK_STATE")
        process.environment = env
        let output = Pipe()
        process.standardOutput = output
        process.standardError = FileHandle.standardError
        do { try process.run() } catch {
            return (false, "self-test did not start: \(error.localizedDescription)", true)
        }
        let deadline = DispatchTime.now() + .seconds(60)
        DispatchQueue.global().asyncAfter(deadline: deadline) { if process.isRunning { process.terminate() } }
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        if process.terminationStatus == 75 {
            return (false, "low free memory", true)
        }
        if process.terminationStatus != 0 || process.terminationReason == .uncaughtSignal {
            return (false, "child exited \(process.terminationStatus)", false)
        }
        for line in data.split(separator: 10) {
            if let obj = try? JSONSerialization.jsonObject(with: Data(line)) as? [String: Any],
               obj["path"] as? String == path.rawValue {
                let ok = obj["ok"] as? Bool ?? false
                let note = obj["note"] as? String ?? ""
                return (ok, note, false)
            }
        }
        return (false, "no self-test result", false)
    }

    // MARK: - Child side (`--rerank-self-test <model dir> <path>`)

    static func selfTest(directory: URL, pathName: String) async throws {
        guard let path = RerankPath(rawValue: pathName) else {
            throw WorkerError.invalid("unknown rerank path \(pathName)")
        }
        // Test-only forced failure hook (stripped by Rust in production).
        if let forced = environment["HEIMDALL_RERANK_TEST_FAIL"] {
            let list = forced.split(separator: ",").map(String.init)
            if list.contains("all") || list.contains(path.rawValue) {
                emit(["path": path.rawValue, "ok": false, "note": "forced self-test failure"])
                return
            }
        }
        // 1. Hardware + kernel unit check for Metal 4 NAX W8A16.
        if path == .naxW8A16 {
            guard SmallMGEMM.tensorOpsAvailable else {
                emit(["path": path.rawValue, "ok": false, "note": "Metal 4 tensor ops unavailable (M1-M4)"])
                return
            }
            var worstRMS: Float = 0
            for rows in [17, 65, 130] {
                let x = Gate.random([rows, 1024], seed: UInt64(rows))
                let w = Gate.random([1024, 1024], seed: 7, scale: 0.05)
                let nw = RerankNaxW8A16.Weight(w)
                eval(nw.arrays)
                let got = RerankNaxW8A16.matmul(x, nw)
                let ref = matmul(x, w.T)
                let rms = SmallMGEMM.relativeRMS(got, ref)
                guard rms.isFinite else {
                    emit(["path": path.rawValue, "ok": false, "note": "non-finite NAX W8A16 kernel output"])
                    return
                }
                worstRMS = max(worstRMS, rms)
            }
            guard worstRMS <= 2.5e-2 else {
                emit(["path": path.rawValue, "ok": false, "note": String(format: "NAX kernel rms %.4f > 0.025", worstRMS)])
                return
            }
        }
        // 2. Tiny end-to-end model fixture check: loads the model in `path` and verifies sensible ranking.
        let model: Qwen3Reranker
        do {
            model = try await Qwen3Reranker(directory: directory, path: path)
        } catch RerankError.paused(let message) {
            fputs("rerank self-test paused: \(message)\n", stderr)
            exit(75)
        }
        var stats: Rerank.Stats? = nil
        let request = Rerank.Request(
            id: 1,
            query: "When is my dentist appointment?",
            documents: [
                "The dentist appointment moved to Thursday at four.",
                "The pizza place on Garbary closes at ten on weekdays.",
            ],
            batch: 2)
        let scores = try model.score(request, stats: &stats)
        let ok = scores.count == 2 && scores.allSatisfy(\.isFinite)
            && scores[0] > 0.5 && scores[1] < 0.5 && scores[0] > scores[1] + 0.3
        let note = String(format: "scores=[%.4f,%.4f]", scores.first ?? -1, scores.last ?? -1)
        emit(["path": path.rawValue, "ok": ok, "note": note])
    }

    static func emit(_ object: [String: Any]) {
        guard var data = try? JSONSerialization.data(withJSONObject: object) else { return }
        data.append(10)
        FileHandle.standardOutput.write(data)
    }
}

/// Metal 4 NAX W8A16 (`bfloat x int8_t -> float`, 64x64 tile, 4 simdgroups) for M5+ GPUs (Apple GPU gen 17+, macOS 26.2+).
/// Per-output-channel symmetric INT8 weights, BF16 activations (zero activation quantization error).
enum RerankNaxW8A16 {
    static let gemmKernel = MLXFast.metalKernel(
        name: "heimdall_rerank_nax_w8a16_64x64", inputNames: ["x", "wq", "ws"], outputNames: ["out"],
        source: """
            const int M = x_shape[0], K = x_shape[1], N = wq_shape[0];
            const int tm = threadgroup_position_in_grid.x;
            const int tn = threadgroup_position_in_grid.y;
            auto A = tensor<device bfloat, dextents<int32_t, 2>, tensor_inline>(
                (device bfloat*)x, dextents<int32_t, 2>(K, M), array<int, 2>{1, K});
            auto B = tensor<device int8_t, dextents<int32_t, 2>, tensor_inline>(
                (device int8_t*)wq, dextents<int32_t, 2>(K, N), array<int, 2>{1, K});
            constexpr auto desc = matmul2d_descriptor(64, 64, static_cast<int>(dynamic_extent), false, true, false);
            matmul2d<desc, execution_simdgroups<4>> op;
            auto mA = A.slice(0, tm * 64);
            auto mB = B.slice(0, tn * 64);
            auto cT = op.template get_destination_cooperative_tensor<decltype(mA), decltype(mB), float>();
            for (uint16_t i = 0; i < cT.get_capacity(); ++i) { if (cT.is_valid_element(i)) cT[i] = 0.0f; }
            op.run(mA, mB, cT);
            for (uint16_t i = 0; i < cT.get_capacity(); ++i) {
                if (!cT.is_valid_element(i)) continue;
                auto idx = cT.get_multidimensional_index(i);
                const int n = tn * 64 + idx[0];
                const int m = tm * 64 + idx[1];
                if (m < M && n < N) {
                    out[(size_t)m * N + n] = static_cast<bfloat>(cT[i] * ws[n]);
                }
            }
            """,
        header: """
            #include <metal_tensor>
            #include <MetalPerformancePrimitives/MetalPerformancePrimitives.h>
            using namespace mpp::tensor_ops;
            """)

    struct Weight {
        let wq: MLXArray   // [N, K] int8
        let ws: MLXArray   // [N] float32
        init(_ w: MLXArray) {
            let wf = w.asType(.float32)
            let amax = maximum(abs(wf).max(axis: -1), MLXArray(Float(1e-8)))
            let scale = amax / Float(127.0)
            let q = clip(round(wf / scale.expandedDimensions(axis: -1)), min: -127.0, max: 127.0).asType(.int8)
            wq = q; ws = scale
        }
        var arrays: [MLXArray] { [wq, ws] }
    }

    static func matmul(_ x: MLXArray, _ w: Weight) -> MLXArray {
        let K = x.dim(-1), M = x.size / K, N = w.wq.dim(0)
        let gridX = ((M + 63) / 64) * 128
        let gridY = (N + 63) / 64
        let out = gemmKernel([x.reshaped(M, K), w.wq, w.ws], grid: (gridX, gridY, 1), threadGroup: (128, 1, 1),
                             outputShapes: [[M, N]], outputDTypes: [.bfloat16])[0]
        return out.reshaped(Array(x.shape.dropLast()) + [N])
    }
}

enum RerankWeight {
    case dense(MLXArray)
    case quantized(QuantizedWeight)
    case naxW8A16(RerankNaxW8A16.Weight)

    @inline(__always) func apply(_ x: MLXArray) -> MLXArray {
        switch self {
        case .dense(let w): return matmul(x, w.T)
        case .quantized(let q): return q.apply(x)
        case .naxW8A16(let nw): return RerankNaxW8A16.matmul(x, nw)
        }
    }

    func rows(_ ids: MLXArray) -> MLXArray {
        switch self {
        case .dense(let w): return w[ids]
        case .quantized(let q): return q.rows(ids)
        case .naxW8A16: fatalError("embed uses dense or quantized weight")
        }
    }

    var arrays: [MLXArray] {
        switch self {
        case .dense(let w): return [w]
        case .quantized(let q): return [q.wq, q.scales] + (q.biases.map { [$0] } ?? [])
        case .naxW8A16(let nw): return nw.arrays
        }
    }
}

final class Qwen3Reranker {
    struct Layer {
        let q, k, v, o: RerankWeight
        let qNorm, kNorm, inputNorm, postNorm: MLXArray
        let gate, up, down: RerankWeight
    }
    let tokenizer: any Tokenizers.Tokenizer
    let embed: RerankWeight
    let norm: MLXArray, head: MLXArray
    let layers: [Layer]
    let heads: Int, kvHeads: Int, headDim: Int, eps: Float, theta: Float, scale: Float
    let suffixIDs: [Int]
    let loadSeconds: Double
    let path: RerankPath
    var swapSamples: [(time: Double, swap: UInt64)] = []
    static let swapWindow = 120.0
    static let minimumFree: UInt64 = 3 << 30

    init(directory: URL, path: RerankPath) async throws {
        self.path = path
        // Admission first: nothing is loaded while memory is short.
        let memory = try MemoryState.current()
        guard memory.free >= Self.minimumFree else { throw RerankError.paused("low free memory") }
        swapSamples = [(ProcessInfo.processInfo.systemUptime, memory.swap)]
        // Uncapped, the lab run peaked near 5 GB and grew swap; weights are ~0.58 GB NAX/INT8 (1.14 GB BF16).
        Memory.cacheLimit = 256 << 20
        Memory.memoryLimit = 3 << 30
        let configURL = directory.appendingPathComponent("config.json")
        let weightsURL = directory.appendingPathComponent("model.safetensors")
        guard FileManager.default.fileExists(atPath: configURL.path),
              FileManager.default.fileExists(atPath: weightsURL.path),
              FileManager.default.fileExists(atPath: directory.appendingPathComponent("tokenizer.json").path) else {
            throw WorkerError.invalid("reranker model directory incomplete: \(directory.path)")
        }
        guard let config = try JSONSerialization.jsonObject(with: Data(contentsOf: configURL)) as? [String: Any],
              config["model_type"] as? String == "qwen3",
              let hidden = config["hidden_size"] as? Int, let count = config["num_hidden_layers"] as? Int,
              let heads = config["num_attention_heads"] as? Int, let kvHeads = config["num_key_value_heads"] as? Int,
              let headDim = config["head_dim"] as? Int,
              let eps = (config["rms_norm_eps"] as? NSNumber)?.floatValue,
              config["tie_word_embeddings"] as? Bool == true
        else { throw WorkerError.invalid("unexpected reranker config") }
        guard config["rope_scaling"] == nil || config["rope_scaling"] is NSNull else {
            throw WorkerError.invalid("rope scaling unsupported")
        }
        self.heads = heads; self.kvHeads = kvHeads; self.headDim = headDim; self.eps = eps
        self.theta = (config["rope_theta"] as? NSNumber)?.floatValue ?? 1_000_000
        self.scale = Float(pow(Double(headDim), -0.5))

        let start = ProcessInfo.processInfo.systemUptime
        tokenizer = try await AutoTokenizer.from(modelFolder: directory)
        guard let yes = tokenizer.convertTokenToId("yes"), let no = tokenizer.convertTokenToId("no") else {
            throw WorkerError.invalid("yes/no tokens missing")
        }
        suffixIDs = tokenizer.encode(text: Rerank.suffix, addSpecialTokens: false)

        func packLinear(_ w: MLXArray) -> RerankWeight {
            switch path {
            case .naxW8A16: return .naxW8A16(RerankNaxW8A16.Weight(w))
            case .int8: return .quantized(QuantizedWeight(w, bits: 8, groupSize: 64))
            case .bf16: return .dense(w)
            }
        }
        func packEmbed(_ w: MLXArray) -> RerankWeight {
            switch path {
            case .naxW8A16, .int8: return .quantized(QuantizedWeight(w, bits: 8, groupSize: 64))
            case .bf16: return .dense(w)
            }
        }

        // Load and pack inside a tight scope so BF16 source arrays are released immediately when quantized.
        let (packedEmbed, loadedNorm, loadedHead, loadedLayers): (RerankWeight, MLXArray, MLXArray, [Layer]) = try {
            let weights = try loadArrays(url: weightsURL)
            func weight(_ name: String) throws -> MLXArray {
                guard let array = weights["model." + name] else { throw WorkerError.invalid("missing weight \(name)") }
                guard array.dtype == .bfloat16 else { throw WorkerError.invalid("weight \(name) is not bfloat16") }
                return array
            }
            let rawEmbed = try weight("embed_tokens.weight")
            let rawNorm = try weight("norm.weight")
            guard rawEmbed.shape.count == 2, rawEmbed.dim(1) == hidden else { throw WorkerError.invalid("embedding shape") }
            // Keep the 2-row yes/no classification head exact BF16 (4 KB) before quantizing the 151k-row table.
            let rawHead = rawEmbed[MLXArray([Int32(no), Int32(yes)])]
            eval(rawHead, rawNorm)
            let packedEmbed = packEmbed(rawEmbed)
            let builtLayers: [Layer] = try (0..<count).map { i in
                let p = "layers.\(i)."
                let layer = Layer(
                    q: packLinear(try weight(p + "self_attn.q_proj.weight")),
                    k: packLinear(try weight(p + "self_attn.k_proj.weight")),
                    v: packLinear(try weight(p + "self_attn.v_proj.weight")),
                    o: packLinear(try weight(p + "self_attn.o_proj.weight")),
                    qNorm: try weight(p + "self_attn.q_norm.weight"),
                    kNorm: try weight(p + "self_attn.k_norm.weight"),
                    inputNorm: try weight(p + "input_layernorm.weight"),
                    postNorm: try weight(p + "post_attention_layernorm.weight"),
                    gate: packLinear(try weight(p + "mlp.gate_proj.weight")),
                    up: packLinear(try weight(p + "mlp.up_proj.weight")),
                    down: packLinear(try weight(p + "mlp.down_proj.weight")))
                eval([layer.qNorm, layer.kNorm, layer.inputNorm, layer.postNorm]
                    + layer.q.arrays + layer.k.arrays + layer.v.arrays + layer.o.arrays
                    + layer.gate.arrays + layer.up.arrays + layer.down.arrays)
                return layer
            }
            return (packedEmbed, rawNorm, rawHead, builtLayers)
        }()
        embed = packedEmbed; norm = loadedNorm; head = loadedHead; layers = loadedLayers
        eval(embed.arrays + [norm, head])
        loadSeconds = ProcessInfo.processInfo.systemUptime - start
        Memory.clearCache()
    }

    /// Before each request: refuse while free memory is short or swap grew within the window (embedder's rule).
    func admit() throws {
        let now = ProcessInfo.processInfo.systemUptime
        let memory = try MemoryState.current()
        swapSamples.removeAll { now - $0.time > Self.swapWindow }
        swapSamples.append((now, memory.swap))
        let lowest = swapSamples.map(\.swap).min() ?? memory.swap
        guard memory.free >= Self.minimumFree else { Memory.clearCache(); throw RerankError.paused("low free memory") }
        guard memory.swap <= lowest + (16 << 20) else { Memory.clearCache(); throw RerankError.paused("swap growing") }
    }

    func encode(_ text: String) -> [Int] { tokenizer.encode(text: text, addSpecialTokens: false) }

    /// mlx_lm's `swiglu` (shapeless compiled silu(gate) * up), so the fused rounding matches the reference.
    static let swiglu: @Sendable (MLXArray, MLXArray) -> MLXArray = compile(shapeless: true) { gate, up in silu(gate) * up }

    /// One decoder layer over `h` [B, L, D] at positions offset ..< offset + L, attending over `prefix` keys/values
    /// (shared, batch 1) followed by its own. Returns the new hidden state and this layer's own keys/values.
    func layer(_ l: Layer, _ h: MLXArray, offset: Int, prefix: (MLXArray, MLXArray)?, full: Bool = true)
        -> (MLXArray?, MLXArray, MLXArray)
    {
        let (B, L) = (h.dim(0), h.dim(1))
        let x = MLXFast.rmsNorm(h, weight: l.inputNorm, eps: eps)
        var q = MLXFast.rmsNorm(l.q.apply(x).reshaped(B, L, heads, -1), weight: l.qNorm, eps: eps).transposed(0, 2, 1, 3)
        var k = MLXFast.rmsNorm(l.k.apply(x).reshaped(B, L, kvHeads, -1), weight: l.kNorm, eps: eps).transposed(0, 2, 1, 3)
        let v = l.v.apply(x).reshaped(B, L, kvHeads, -1).transposed(0, 2, 1, 3)
        q = MLXFast.RoPE(q, dimensions: headDim, traditional: false, base: theta, scale: 1, offset: offset)
        k = MLXFast.RoPE(k, dimensions: headDim, traditional: false, base: theta, scale: 1, offset: offset)
        guard full else { return (nil, k, v) }
        var keys = k, values = v
        if let (pk, pv) = prefix {
            keys = concatenated([broadcast(pk, to: [B, pk.dim(1), pk.dim(2), pk.dim(3)]), k], axis: 2)
            values = concatenated([broadcast(pv, to: [B, pv.dim(1), pv.dim(2), pv.dim(3)]), v], axis: 2)
        }
        // Causal, aligned to the last key: row i sees the prefix and its own tokens up to i; right padding is never seen.
        let attended = MLXFast.scaledDotProductAttention(queries: q, keys: keys, values: values, scale: scale, mask: .causal)
        var out = h + l.o.apply(attended.transposed(0, 2, 1, 3).reshaped(B, L, -1))
        let y = MLXFast.rmsNorm(out, weight: l.postNorm, eps: eps)
        out = out + l.down.apply(Self.swiglu(l.gate.apply(y), l.up.apply(y)))
        return (out, k, v)
    }

    func score(_ request: Rerank.Request, stats: inout Rerank.Stats?) throws -> [Float] {
        let start = ProcessInfo.processInfo.systemUptime
        Memory.peakMemory = 0
        let documents = request.documents ?? []
        guard documents.count <= Rerank.maxDocuments else { throw WorkerError.invalid("too many documents (max \(Rerank.maxDocuments))") }
        let maxDoc = max(1, min(request.max_doc_tokens ?? Rerank.defaultMaxDocTokens, 2048))
        let batch = max(1, min(request.batch ?? Rerank.defaultBatch, 128))
        let query = request.query ?? ""
        let instruction = request.instruction ?? Rerank.instruct
        var scores = [Float](repeating: 0, count: documents.count)
        var tokens = 0
        if !documents.isEmpty {
            let prefixIDs = encode(Rerank.prefix + "<Instruct>: \(instruction)\n<Query>: \(query)\n<Document>:")
            // Prefix keys/values once per request; the last layer's attention and MLP are not needed for them.
            var cache: [(MLXArray, MLXArray)] = []
            var h = embed.rows(MLXArray(prefixIDs.map(Int32.init)).reshaped(1, -1))
            for (i, l) in layers.enumerated() {
                let (next, k, v) = layer(l, h, offset: 0, prefix: nil, full: i < layers.count - 1)
                cache.append((k, v))
                if let next { h = next }
            }
            eval(cache.flatMap { [$0.0, $0.1] })
            let P = prefixIDs.count
            let sequences = documents.map { Array(encode(" " + $0).prefix(maxDoc)) + suffixIDs }
            tokens = sequences.reduce(0) { $0 + $1.count }
            // Stable like Python's sorted(): ties keep input order, so batches match the reference.
            let order = sequences.indices.sorted { (sequences[$0].count, $0) < (sequences[$1].count, $1) }
            for s in stride(from: 0, to: order.count, by: batch) {
                let index = Array(order[s ..< min(s + batch, order.count)])
                let B = index.count
                let L = index.map { sequences[$0].count }.max()!
                var flat: [Int32] = []
                flat.reserveCapacity(B * L)
                for i in index { flat += sequences[i].map(Int32.init) + [Int32](repeating: 0, count: L - sequences[i].count) }
                var x = embed.rows(MLXArray(flat).reshaped(B, L))
                for (l, kv) in zip(layers, cache) { x = layer(l, x, offset: P, prefix: kv).0! }
                let last = MLXArray(index.map { Int32(sequences[$0].count - 1) })
                let rows = takeAlong(x, broadcast(last.reshaped(B, 1, 1), to: [B, 1, x.dim(2)]), axis: 1).reshaped(B, -1)
                let logits = matmul(MLXFast.rmsNorm(rows, weight: norm, eps: eps), head.T).asType(.float32)
                let p = softmax(logits, axis: -1)[0..., 1]
                eval(p)
                for (j, value) in zip(index, p.asArray(Float.self)) { scores[j] = value }
            }
        }
        guard scores.allSatisfy(\.isFinite) else { throw WorkerError.invalid("nonfinite rerank score") }
        stats = .init(seconds: ProcessInfo.processInfo.systemUptime - start, load_seconds: loadSeconds, tokens: tokens,
            peak_bytes: Memory.peakMemory, active_bytes: Memory.activeMemory, batch: batch)
        return scores
    }
}
