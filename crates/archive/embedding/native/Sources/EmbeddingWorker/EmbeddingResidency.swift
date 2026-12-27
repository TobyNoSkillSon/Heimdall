import Foundation

/// The JSONL worker serializes requests. A transition completes retirement (including
/// the autorelease pool) before calling the other factory. A leaked borrow fails closed.
final class EmbeddingResidency {
    enum Backend { case gpu, ane }
    enum Failure: Error { case stillRetained, reentrant }
    private(set) var current: Backend?
    private(set) var owner: AnyObject?
    private weak var retired: AnyObject?
    private var pendingClear: Backend?
    private var transitioning = false

    func select(_ next: Backend?, drain: (Backend) -> Void, clear: (Backend) -> Void,
                load: () throws -> AnyObject?) throws {
        guard !transitioning else { throw Failure.reentrant }
        guard retired == nil else { throw Failure.stillRetained }
        transitioning = true
        defer { transitioning = false }
        if let old = pendingClear {
            // A previous borrower outlived its scope. Its last buffers can only
            // enter the allocator cache once that borrower is gone.
            clear(old)
            pendingClear = nil
        }
        if current == next { return }
        if let old = current {
            current = nil
            autoreleasepool {
                drain(old)
                retired = owner
                owner = nil
            }
            guard retired == nil else {
                pendingClear = old
                throw Failure.stillRetained
            }
            clear(old)
        }
        guard let next else { return }
        do {
            owner = try autoreleasepool(invoking: load)
            if owner != nil { current = next }
            else { drain(next); clear(next) }
        } catch {
            drain(next)
            clear(next)
            throw error
        }
    }
}

/// Persist only successful checks, never reference embeddings. A replaced checkpoint,
/// converted bundle, OS or worker requires a fresh comparison.
struct EmbeddingParity: Codable {
    let identity: [String]
    let passed: Set<String>

    static func identity(weights: URL, assets: URL, build: String) throws -> [String] {
        let fm = FileManager.default
        var files = [weights.appendingPathComponent("model.safetensors"), weights.appendingPathComponent("config.json")]
        for bundle in try fm.contentsOfDirectory(at: assets, includingPropertiesForKeys: nil)
            where bundle.pathExtension == "mlmodelc" {
            files.append(bundle)
            for path in try fm.subpathsOfDirectory(atPath: bundle.path) {
                files.append(bundle.appendingPathComponent(path))
            }
        }
        guard files.count > 2 else { return [] }
        return [build] + (try files.map { file in
            let a = try fm.attributesOfItem(atPath: file.path)
            guard let date = a[.modificationDate] as? Date, let inode = a[.systemFileNumber] as? NSNumber,
                  let size = a[.size] as? NSNumber else { throw CocoaError(.fileReadUnknown) }
            return "\(file.path)|\(inode)|\(size)|\(date.timeIntervalSince1970.bitPattern)"
        }).sorted()
    }

    func matches(_ key: [String], required: Set<String>) -> Bool {
        !key.isEmpty && key == identity && !required.isEmpty && required.isSubset(of: passed)
    }

    // A single audio encoder serves both lengths. Never enable it on a partial pass.
    func permits(_ name: String) -> Bool {
        passed.contains(name) && (name != "audio" || passed.contains("audio20"))
    }

    static func accepts(_ value: [Float], reference: [Float], media: Bool = false, cosine: ([Float], [Float]) -> Double) -> Bool {
        value.count == 768 && reference.count == 768 && value.allSatisfy(\.isFinite)
            && reference.allSatisfy(\.isFinite) && EmbeddingCapabilities.passesParity(cosine(value, reference), media: media)
    }
}
