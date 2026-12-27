// Standalone Swift test with EmbeddingResidency.swift and EmbeddingCapabilities.swift.
// No model framework, model assets, worker subprocesses or hardware probes.
import Foundation

private final class Ledger {
    var live = 0
    var events = [String]()
}
private final class Weights {
    let ledger: Ledger
    let name: String
    init(_ ledger: Ledger, _ name: String) {
        precondition(ledger.live == 0)
        self.ledger = ledger
        self.name = name
        ledger.live += 1
        ledger.events.append("load \(name)")
    }
    deinit {
        ledger.live -= 1
        ledger.events.append("release \(name)")
    }
}

@main struct ResidencyTests {
    enum TestFailure: Error { case expected }
    static func main() throws {
        let state = EmbeddingResidency()
        let ledger = Ledger()
        func drain(_ backend: EmbeddingResidency.Backend) { ledger.events.append("drain \(backend)") }
        func clear(_ backend: EmbeddingResidency.Backend) { ledger.events.append("clear \(backend)") }
        func select(_ kind: EmbeddingResidency.Backend?) throws {
            try state.select(kind, drain: drain, clear: clear) { Weights(ledger, String(describing: kind!)) }
        }
        precondition(state.owner == nil && state.current == nil)
        // Warm live requests load no GPU. Overflow switches once and stays on
        // GPU for every remaining group. Restoration is a new request.
        try select(.ane)
        try select(.ane)
        precondition(ledger.events == ["load ane"])
        try select(.gpu)
        try select(.gpu)
        try select(.ane)
        precondition(ledger.events == ["load ane", "drain ane", "release ane", "clear ane",
            "load gpu", "drain gpu", "release gpu", "clear gpu", "load ane"])
        var borrowed = state.owner
        do {
            try withExtendedLifetime(borrowed) { try select(.gpu) }
            preconditionFailure("overlapping load")
        } catch EmbeddingResidency.Failure.stillRetained {}
        precondition(state.owner == nil && state.current == nil && ledger.live == 1)
        do {
            try withExtendedLifetime(borrowed) { try select(.gpu) }
            preconditionFailure("retry ignored a live borrower")
        } catch EmbeddingResidency.Failure.stillRetained {}
        borrowed = nil
        try select(.gpu)
        precondition(ledger.events.suffix(3) == ["release ane", "clear ane", "load gpu"])
        do {
            try state.select(.ane, drain: drain, clear: clear) { throw TestFailure.expected }
            preconditionFailure("swallowed load error")
        } catch TestFailure.expected {}
        precondition(ledger.live == 0 && state.current == nil)
        try state.select(.ane, drain: drain, clear: clear) { nil }
        precondition(state.current == nil && state.owner == nil)
        do {
            try state.select(.gpu, drain: drain, clear: clear) { try select(.ane); return nil }
            preconditionFailure("nested transition")
        } catch EmbeddingResidency.Failure.reentrant {}
        for _ in 0..<20 {
            try select(.gpu)
            try select(.ane)
            try select(nil)
        }
        precondition(ledger.live == 0)
        let good = [Float](repeating: 1, count: 768)
        let bad = [Float](repeating: .nan, count: 768)
        precondition(EmbeddingParity.accepts(good, reference: good) { _,_ in 0.999 })
        precondition(!EmbeddingParity.accepts(good, reference: good) { _,_ in 0.9989 })
        precondition(!EmbeddingParity.accepts(bad, reference: good) { _,_ in 1 })
        precondition(!EmbeddingParity.accepts([], reference: good) { _,_ in 1 })
        precondition(EmbeddingParity.accepts(good, reference: good, media: true) { _,_ in 0.990 })
        precondition(!EmbeddingParity.accepts(good, reference: good, media: true) { _,_ in 0.98999 })
        precondition(!EmbeddingParity.accepts(good, reference: good, media: true) { _,_ in .nan })
        let partial = EmbeddingParity(identity: ["A"], passed: ["b8_l64", "image", "audio"])
        precondition(partial.matches(["A"], required: ["b8_l64"]))
        precondition(partial.permits("image") && partial.permits("b8_l64") && !partial.permits("audio"))
        let noVision = EmbeddingParity(identity: ["A"], passed: ["b8_l64", "audio", "audio20"])
        precondition(noVision.permits("audio") && !noVision.permits("image") && noVision.permits("b8_l64"))
        precondition(!noVision.matches(["A"], required: ["b8_l64", "b1_l640"]))
        let record = EmbeddingParity(identity: ["A"], passed: ["image", "b8_l64"])
        let data = try JSONEncoder().encode(record)
        let receipt = try JSONDecoder().decode(EmbeddingParity.self, from: data)
        precondition(receipt.matches(["A"], required: record.passed))
        precondition(!receipt.matches(["B"], required: record.passed))
        precondition(!receipt.matches([], required: record.passed))
        precondition(!receipt.matches(["A"], required: record.passed.union(["audio"])))
        precondition(!receipt.passed.contains("audio") && receipt.passed.contains("image"))
        print("CPU residency, overflow, failure, stale receipt and independent parity checks passed")
    }
}
