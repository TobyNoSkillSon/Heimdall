import Accelerate
import Compression
import CryptoKit
import Darwin
import Foundation

/// A pinned, weightless MIL graph plus a packing plan. The only parameter source is the
/// locally installed BF16 checkpoint. No Core ML or MLX initialization in this file.
enum ANEConversion {
    static let sourceHash = "197a32965d4b1105faf060417baa899e193fb73cd401f42ec9295234d5553d79"
    static let templateHash = "67438cb2a0a7af9da86a6881aec2e287976f6c1f5dd293c921b30f0cde43c920"
    static let revision = "914f7f89142e33e77833254d9c9b90c3cef7303b"
    static let fm = FileManager.default
    static let graph = Bundle.main.executableURL!.deletingLastPathComponent().appendingPathComponent("ane-graphs.deflate")
    enum Failure: Error { case invalid(String) }
    struct Row: Decodable {
        let offset, size, start: Int
        let name, op: String
    }
    struct Tower: Decodable {
        let folder: String
        let files: [String:Data]
        let digests: [String:String]
        let rows: [Row]
    }
    static func sha(_ bytes: Data) -> String {
        SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
    }

    static func templates(_ url: URL) throws -> [Tower] {
        let packed = try Data(contentsOf: url)
        guard sha(packed) == templateHash else { throw Failure.invalid("template") }
        var json = Data(count: 16 << 20)
        let n = json.withUnsafeMutableBytes { dst in
            packed.withUnsafeBytes { src in
                compression_decode_buffer(dst.bindMemory(to: UInt8.self).baseAddress!, dst.count,
                    src.bindMemory(to: UInt8.self).baseAddress!, src.count, nil, COMPRESSION_ZLIB)
            }
        }
        guard n > 0 && n < json.count else { throw Failure.invalid("deflate") }
        json.count = n
        return try JSONDecoder().decode([Tower].self, from: json)
    }

    struct Checkpoint {
        let bytes: Data
        let tensors: [String:Range<Int>]
        init(_ url: URL) throws {
            let data = try Data(contentsOf: url, options: .alwaysMapped)
            guard data.count == 1_488_915_288, sha(data) == sourceHash else { throw Failure.invalid("BF16") }
            let start = 8 + data.withUnsafeBytes { $0.loadUnaligned(as: Int.self) }
            let header = try JSONSerialization.jsonObject(with: data[8..<start]) as? [String:Any]
            var ranges = [String:Range<Int>]()
            for (name, object) in header ?? [:] {
                guard let info = object as? [String:Any], info["dtype"] as? String == "BF16",
                      let pair = info["data_offsets"] as? [Int], pair.count == 2 else { continue }
                ranges[name] = (start + pair[0])/2 ..< (start + pair[1])/2
            }
            bytes = data
            tensors = ranges
        }

        func materialize(_ mil: Data) throws -> Data {
            var out = Data()
            out.reserveCapacity(mil.count)
            var cursor = 0
            let regex = try NSRegularExpression(pattern: #"\{\{((?:language_model|audio_tower)\.[a-zA-Z0-9_.]+)\}\}"#)
            // The pinned MIL is ASCII. Use byte offsets, leaving formatting and unrelated braces intact.
            let text = String(decoding: mil, as: UTF8.self)
            for match in regex.matches(in: text, range: NSRange(location: 0, length: mil.count)) {
                let key = String(decoding: mil[Range(match.range(at: 1))!], as: UTF8.self)
                guard let range = tensors[key], range.count == 1 else { throw Failure.invalid(key) }
                let bits = bytes.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: range.lowerBound * 2, as: UInt16.self) }
                let x = Float(bitPattern: UInt32(bits) << 16)
                out.append(mil[cursor..<match.range.location])
                out.append(contentsOf: String(format: "%a", Double(max(-65504, min(65504, x)))).utf8)
                cursor = NSMaxRange(match.range)
            }
            out.append(mil[cursor...])
            return out
        }

        func write(_ tower: Tower, to folder: URL) throws {
            for (path, data) in tower.files {
                let file = folder.appendingPathComponent(path)
                try fm.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
                let bytes = path == "model.mil" ? try materialize(data) : data
                guard sha(bytes) == tower.digests[path] else { throw Failure.invalid(path) }
                try bytes.write(to: file)
            }
            let file = folder.appendingPathComponent("weights/weight.bin")
            try fm.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            guard fm.createFile(atPath: file.path, contents: nil) else { throw Failure.invalid("output") }
            let output = try FileHandle(forWritingTo: file)
            defer { try? output.close() }
            var header = Data(count: 64)
            header.withUnsafeMutableBytes { p in
                p.storeBytes(of: UInt32(tower.rows.count), as: UInt32.self)
                p.storeBytes(of: UInt32(2), toByteOffset: 4, as: UInt32.self)
            }
            try output.write(contentsOf: header)
            try bytes.withUnsafeBytes { source in
                let bf = source.bindMemory(to: UInt16.self)
                for row in tower.rows {
                    guard try output.offset() == row.offset else { throw Failure.invalid("offset") }
                    var block = Data(count: 64 + ((row.size + 63) & ~63))
                    try block.withUnsafeMutableBytes { p in
                        p.storeBytes(of: UInt32(0xdeadbeef), as: UInt32.self)
                        p.storeBytes(of: UInt32(1), toByteOffset: 4, as: UInt32.self)
                        p.storeBytes(of: row.size, toByteOffset: 8, as: Int.self)
                        p.storeBytes(of: row.offset + 64, toByteOffset: 16, as: Int.self)
                        let dst = UnsafeMutableRawBufferPointer(rebasing: p[64..<(64 + row.size)]).bindMemory(to: Float16.self)
                        if row.op == "constant" {
                            try ANEConversion.constant(row, dst)
                        } else {
                            guard let range = tensors[row.name] else { throw Failure.invalid(row.name) }
                            try ANEConversion.convert(row, UnsafeBufferPointer(rebasing: bf[range]), dst)
                        }
                    }
                    try output.write(contentsOf: block)
                }
            }
            let result = try Data(contentsOf: file, options: .alwaysMapped)
            guard sha(result) == tower.digests["weights/weight.bin"] else { throw Failure.invalid(tower.folder) }
        }
    }

    private static func convert(_ row: Row, _ src: UnsafeBufferPointer<UInt16>,
                                _ dst: UnsafeMutableBufferPointer<Float16>) throws {
        @inline(__always) func read(_ i: Int) -> Float { Float(bitPattern: UInt32(src[i]) << 16) }
        switch row.op {
        case "direct", "scale":
            guard row.start + dst.count <= src.count else { throw Failure.invalid(row.name) }
            if row.op == "direct" {
                for i in dst.indices { dst[i] = Float16(read(i + row.start)) }
            } else {
                let scale = Float(1 / sqrt(512.0))
                for i in dst.indices { dst[i] = Float16(read(i + row.start) * scale) }
            }
        case "patch_conv":
            for i in dst.indices { dst[i] = Float16(read(i / 768 * 768 + i % 256 * 3 + i / 256 % 3)) }
        case "pos_emb":
            for i in dst.indices {
                let channel = i / 2340
                dst[i] = Float16(read(i % 60 * 768 + channel) + read((10240 + i / 60 % 39) * 768 + channel))
            }
        case "audio_q_scale":
            let scale = Float(1 / sqrt(128.0) / log(2.0))
            for i in dst.indices {
                let x = read(i)
                dst[i] = Float16(scale * (x > 20 ? x : log1pf(expf(x))))
            }
        case "audio_rel_d":
            // One 1024² projection at a time. Match the original 13-row GEMM and BF16-rounded signal.
            var matrix = [Float](repeating: 0, count: src.count)
            for i in matrix.indices { matrix[i] = read(i) }
            var rel = [Float](repeating: 0, count: 13 * 1024)
            cblas_sgemm(CblasColMajor, CblasTrans, CblasNoTrans, 1024, 13, 1024,
                        1, matrix, 1024, signal, 1024, 0, &rel, 1024)
            for i in dst.indices {
                dst[i] = Float16(rel[(12 - i / 128 % 12) * 1024 + i / 1536 * 128 + i % 128])
            }
        default: throw Failure.invalid(row.op)
        }
    }

    static let signal: [Float] = (0..<(13 * 1024)).map { i in
        let angle = Double(12 - i / 1024) * exp(-log(10000.0) / 511.0 * Double(i % 512))
        let bits = Float(i % 1024 < 512 ? sin(angle) : cos(angle)).bitPattern
        return Float(bitPattern: (bits &+ 32767 &+ ((bits >> 16) & 1)) & 0xffff0000)
    }

    private static func constant(_ row: Row, _ dst: UnsafeMutableBufferPointer<Float16>) throws {
        switch row.name {
        case "ple_all_bias_0": break // zero initialized
        case "causal":
            for i in dst.indices { dst[i] = i % 500 < i / 500 ? -10000 : -0.0 }
        case "sw_add_mask":
            for i in dst.indices { dst[i] = abs(i % 640 - i / 640) > 512 ? -10000 : -0.0 }
        case "rope_sin", "rope_cos":
            let length = dst.count / row.start
            let theta = row.start == 128 ? 10000.0 : 1000000.0
            for j in 0..<row.start {
                let inv = 1 / pow(theta, Double(j) / Double(row.start))
                for t in 0..<length {
                    let x = Double(t) * inv
                    dst[j * length + t] = Float16(Float(row.name == "rope_cos" ? cos(x) : sin(x)))
                }
            }
        case "sin_x", "sin_y", "cos_x", "cos_y":
            for i in dst.indices {
                let coordinate = row.name.hasSuffix("x") ? i / 16 % 60 : i / 960
                let x = Double(coordinate) / pow(100, Double(i % 16) / 16)
                dst[i] = Float16(Float(row.name.hasPrefix("cos") ? cos(x) : sin(x)))
            }
        default: throw Failure.invalid(row.name)
        }
    }
}

extension ANEConversion {
    // Public model roots are writable. Private bundles are sealed, so put their derived
    // files in the worker's private state directory, never in the application.
    static func root(_ weights: URL) -> URL {
        let parent = weights.deletingLastPathComponent()
        if parent.resolvingSymlinksInPath().pathComponents.contains(where: { $0.hasSuffix(".app") }),
           let state = ProcessInfo.processInfo.environment["HEIMDALL_EMBED_STATE"], !state.isEmpty {
            return URL(fileURLWithPath: state).appendingPathComponent("embeddinggemma2")
        }
        return parent
    }
    static func directory(_ weights: URL) -> URL { root(weights).appendingPathComponent("ane") }
    private static let owned = ".generated-by-heimdall"
    private static let failed = ".ane-failed"
    private static func stamp(_ file: URL) -> String {
        guard let a = try? fm.attributesOfItem(atPath: file.path),
              let date = a[.modificationDate] as? Date else { return "missing" }
        return "\(a[.systemFileNumber] ?? 0):\(a[.size] ?? 0):\(date.timeIntervalSince1970.bitPattern)"
    }
    private static func key(_ weights: URL) -> Data {
        let source = weights.appendingPathComponent("model.safetensors")
        let worker = stamp(URL(fileURLWithPath: CommandLine.arguments[0]).resolvingSymlinksInPath())
        return Data("heimdall-ane-v1|\(worker)|\(revision)|\(templateHash)|\(ProcessInfo.processInfo.operatingSystemVersionString)|\(stamp(source))".utf8)
    }
    private static func locked<T>(_ weights: URL, _ body: (URL, Data) throws -> T) throws -> T {
        let parent = root(weights)
        guard !parent.resolvingSymlinksInPath().pathComponents.contains(where: { $0.hasSuffix(".app") }) else {
            throw Failure.invalid("read-only bundle")
        }
        try fm.createDirectory(at: parent, withIntermediateDirectories: true)
        let fd = open(parent.appendingPathComponent(".ane.lock").path, O_CREAT | O_RDWR | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw Failure.invalid("lock") }
        defer { close(fd) }
        guard flock(fd, LOCK_EX) == 0 else { throw Failure.invalid("lock") }
        return try body(parent, key(weights))
    }
    private static func generated(_ dir: URL) -> Bool {
        guard (try? fm.attributesOfItem(atPath: dir.path)[.type] as? FileAttributeType) == .typeDirectory,
              (try? fm.attributesOfItem(atPath: dir.appendingPathComponent(owned).path)[.type] as? FileAttributeType) == .typeRegular else { return false }
        return (try? Data(contentsOf: dir.appendingPathComponent(owned)))?.starts(with: "heimdall-ane-v1|".utf8) == true
    }
    private static func receipt(_ dir: URL, _ key: Data) throws -> Data {
        var result = key
        for folder in ["trunk_multifunc_fp16", "audio_f2000_fp16", "vision_960x624_chunked_fp16"] {
            for path in ["model.mil", "metadata.json", "coremldata.bin", "analytics/coremldata.bin", "weights/weight.bin"] {
                let file = dir.appendingPathComponent(folder + ".mlmodelc/" + path)
                guard try fm.attributesOfItem(atPath: file.path)[.type] as? FileAttributeType == .typeRegular,
                      file.resolvingSymlinksInPath().path == dir.resolvingSymlinksInPath().appendingPathComponent(folder + ".mlmodelc/" + path).path else {
                    throw Failure.invalid(path)
                }
                result.append(contentsOf: ("\n" + stamp(file)).utf8)
            }
        }
        return result
    }
    private static func discard(_ dir: URL) throws {
        if generated(dir) { try fm.removeItem(at: dir) }
    }
    static func invalidate(weightsDirectory weights: URL) {
        try? locked(weights) { parent, stamp in
            try? stamp.write(to: parent.appendingPathComponent(failed), options: .atomic)
            try discard(directory(weights))
        }
    }

    /// The lock covers the whole conversion. A killed writer leaves only its marked
    /// staging folder. Never replace a symlink, an unmarked folder or a source file.
    static func prepare(weightsDirectory weights: URL, template: URL = graph) -> Bool {
        (try? locked(weights) { parent, stamp -> Bool in
            let dest = directory(weights)
            let marker = parent.appendingPathComponent(failed)
            let stage = parent.appendingPathComponent(".ane-staging")
            try discard(stage)
            if (try? Data(contentsOf: marker)) == stamp {
                try discard(dest)
                return false
            }
            if generated(dest), let saved = try? Data(contentsOf: dest.appendingPathComponent(owned)),
               saved.starts(with: stamp + Data([10])) {
                if (try? receipt(dest, stamp)) == saved { return true }
                try? stamp.write(to: marker, options: .atomic)
                try discard(dest)
                return false
            }
            do {
                try discard(dest)
                guard !fm.fileExists(atPath: dest.path) else { throw Failure.invalid("unmanaged directory") }
                let plan = try templates(template)
                let checkpoint = try Checkpoint(weights.appendingPathComponent("model.safetensors"))
                try fm.createDirectory(at: stage, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
                do { try stamp.write(to: stage.appendingPathComponent(owned)) }
                catch { try? fm.removeItem(at: stage); throw error }
                defer { try? discard(stage) }
                for tower in plan { try checkpoint.write(tower, to: stage.appendingPathComponent(tower.folder)) }
                try receipt(stage, stamp).write(to: stage.appendingPathComponent(owned), options: .atomic)
                guard key(weights) == stamp else { throw Failure.invalid("source changed") }
                guard renamex_np(stage.path, dest.path, UInt32(RENAME_EXCL)) == 0 else { throw Failure.invalid("publish") }
                try? fm.removeItem(at: marker)
                return true
            } catch {
                try? stamp.write(to: marker, options: .atomic)
                return false
            }
        }) ?? false
    }
}
