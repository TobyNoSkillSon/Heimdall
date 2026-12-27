// Standalone CPU integration test. Inputs: pinned checkpoint, graph, reference directory, scratch parent.
import Foundation

@main struct ConversionTests {
    static func main() throws {
        let args = CommandLine.arguments.dropFirst().map { URL(fileURLWithPath: $0) }
        precondition(args.count == 4)
        let fm = FileManager.default
        let scratch = args[3].appendingPathComponent(UUID().uuidString)
        func fixture(_ name: String) throws -> URL {
            let weights = scratch.appendingPathComponent(name + "/weights")
            try fm.createDirectory(at: weights, withIntermediateDirectories: true)
            return weights
        }
        func prepare(_ weights: URL) -> Bool { ANEConversion.prepare(weightsDirectory: weights, template: args[1]) }
        func clean(_ weights: URL) -> Bool {
            let parent = weights.deletingLastPathComponent()
            return !fm.fileExists(atPath: parent.appendingPathComponent("ane").path)
                && !fm.fileExists(atPath: parent.appendingPathComponent(".ane-staging").path)
                && fm.fileExists(atPath: parent.appendingPathComponent(".ane-failed").path)
        }
        let weights = try fixture("valid")
        let source = weights.appendingPathComponent("model.safetensors")
        try fm.linkItem(at: args[0], to: source)
        let dest = ANEConversion.directory(weights)
        let start = ProcessInfo.processInfo.systemUptime
        precondition(prepare(weights))
        print("Cold prepare seconds", ProcessInfo.processInfo.systemUptime - start)
        let plan = try ANEConversion.templates(args[1])
        precondition(plan.count == 3)
        for tower in plan {
            precondition(tower.digests.count == 5)
            for path in tower.digests.keys {
                let rel = tower.folder + "/" + path
                precondition(fm.contentsEqual(atPath: dest.appendingPathComponent(rel).path,
                                               andPath: args[2].appendingPathComponent(rel).path), rel)
            }
        }
        let warm = ProcessInfo.processInfo.systemUptime
        precondition(prepare(weights))
        print("Warm prepare seconds", ProcessInfo.processInfo.systemUptime - warm)
        ANEConversion.invalidate(weightsDirectory: weights)
        precondition(clean(weights) && !prepare(weights) && clean(weights))
        let original = try Data(contentsOf: source, options: .alwaysMapped)
        precondition(ANEConversion.sha(original) == ANEConversion.sourceHash)
        let missing = try fixture("missing")
        precondition(!prepare(missing) && clean(missing))
        try Data([1]).write(to: missing.appendingPathComponent("model.safetensors"))
        precondition(!prepare(missing) && clean(missing))
        let damaged = try fixture("damaged")
        try fm.linkItem(at: args[0], to: damaged.appendingPathComponent("model.safetensors"))
        precondition(prepare(damaged))
        try Data([1]).write(to: ANEConversion.directory(damaged).appendingPathComponent(plan[0].folder + "/model.mil"))
        precondition(!prepare(damaged) && clean(damaged) && !prepare(damaged))
        let external = try fixture("external")
        let link = ANEConversion.directory(external)
        try fm.createSymbolicLink(at: link, withDestinationURL: weights)
        precondition(!prepare(external))
        ANEConversion.invalidate(weightsDirectory: external)
        precondition(fm.fileExists(atPath: link.appendingPathComponent("model.safetensors").path))
        let bad = try fixture("bad-template")
        precondition(!ANEConversion.prepare(weightsDirectory: bad, template: missing.appendingPathComponent("model.safetensors")) && clean(bad))
        print("15 identical files. Cold, warm, invalidation, missing, corrupt, tamper, symlink and template cases passed.")
    }
}
