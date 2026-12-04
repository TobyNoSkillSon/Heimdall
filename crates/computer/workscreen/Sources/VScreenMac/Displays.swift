// Display changes, done only by the display holder (heimdall-workscreen-displays). After the 14 Nov freeze (48
// virtual displays removed at once stopped every windowed app until a forced restart) every change here is one
// display at a time, under one lock, followed by a wait until the window server answers quickly again, with the user's
// main display checked before and after; at most `Limits.maxScreens` exist.
import AppKit
import CoreGraphics
import CPrivate
import VScreenCore

public enum Displays {
    static let lock = NSRecursiveLock()
    static var held: [CGDirectDisplayID: (display: CGVirtualDisplay, slot: UInt32)] = [:]
    static var lastChange = Date.distantPast
    /// Refresh of each work screen; the VM run measures window-server cost at 30, 10 and 2 Hz.
    public static var hz: Double = Double(ProcessInfo.processInfo.environment["WS_HZ"] ?? "") ?? 30

    public static func active() -> [CGDirectDisplayID] {
        var n: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &n)
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(n))
        CGGetActiveDisplayList(n, &ids, &n)
        return Array(ids.prefix(Int(n)))
    }

    /// The user's main display now.
    public static func main() -> MainDisplay {
        let id = CGMainDisplayID()
        let b = CGDisplayBounds(id)
        let mode = CGDisplayCopyDisplayMode(id)
        return MainDisplay(id: id, width: Int(b.width), height: Int(b.height), pixelWidth: mode?.pixelWidth ?? 0,
                           pixelHeight: mode?.pixelHeight ?? 0, refresh: mode?.refreshRate ?? 0, x: Int(b.minX), y: Int(b.minY),
                           mirrored: CGDisplayIsInMirrorSet(id) != 0)
    }

    /// One window-server round trip, in milliseconds.
    public static func pingMs() -> Double {
        let t0 = Date()
        _ = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID)
        return Date().timeIntervalSince(t0) * 1000
    }

    /// Waits until the window server has answered quickly three times in a row and `Limits.settle` has passed since the
    /// last change. False when it is still slow after `seconds`.
    @discardableResult
    public static func waitHealthy(seconds: Double = 30) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        var samples: [Double] = []
        while Date() < deadline {
            let since = Date().timeIntervalSince(lastChange)
            if since < Limits.settle { usleep(useconds_t((Limits.settle - since) * 1_000_000)) }
            samples.append(pingMs())
            if Health.healthy(samples) { return true }
            usleep(100_000)
        }
        return false
    }

    public static var count: Int { lock.lock(); defer { lock.unlock() }; return held.count }

    /// Work screens on the system now, whoever made them (vendor 0x4844, product 0x5653): the cap holds even if a second
    /// helper is still finishing.
    public static func systemWide() -> Int {
        active().filter { CGDisplayVendorNumber($0) == 0x4844 && CGDisplayModelNumber($0) == 0x5653 }.count
    }

    /// Waits for a healthy window server for as long as it takes, up to `limit` (a display change never goes ahead while
    /// it is slow); true when healthy.
    @discardableResult
    static func waitHealthyPatiently(limit: Double = 600) -> Bool {
        let deadline = Date().addingTimeInterval(limit)
        while Date() < deadline { if waitHealthy(seconds: 30) { return true } }
        return false
    }

    /// Makes one work screen, placed off the top-right corner of the user's displays. Refuses past the cap, when the window
    /// server is not healthy, and when his main display changed; removes it again if macOS put it beside his display.
    public static func add(width: Int = 1280, height: Int = 800) throws -> (CGDirectDisplayID, CGRect) {
        lock.lock(); defer { lock.unlock() }
        guard held.count < Limits.maxScreens, systemWide() < Limits.maxScreens else {
            throw VError("\(Limits.maxScreens) work screens exist; that is the limit")
        }
        guard waitHealthy() else { throw VError("the window server is slow to answer; no work screen was made") }
        let before = main()
        let slot = (UInt32(1)...UInt32(Limits.maxScreens)).first { s in !held.values.contains { $0.slot == s } } ?? 1
        var made: CGVirtualDisplay? = DispatchQueue.main.sync {
            let d = CGVirtualDisplayDescriptor()
            d.queue = DispatchQueue.main
            d.name = "Heimdall Work Screen"
            d.maxPixelsWide = UInt32(width); d.maxPixelsHigh = UInt32(height)
            d.sizeInMillimeters = CGSize(width: Double(width) * 0.2646, height: Double(height) * 0.2646)   // 96 dpi
            // vendor 0x4844 and product 0x5653 mark a work screen (Heimdall's capture can skip it by these)
            d.serialNum = 0x48454D00 + slot; d.productID = 0x5653; d.vendorID = 0x4844
            guard let vd = CGVirtualDisplay(descriptor: d) else { return nil }
            let s = CGVirtualDisplaySettings()
            s.hiDPI = 0
            s.modes = [CGVirtualDisplayMode(width: UInt32(width), height: UInt32(height), refreshRate: hz)]
            return vd.apply(s) ? vd : nil
        }
        lastChange = Date()
        guard let id = made?.displayID else { throw VError("macOS refused another work screen") }
        held[id] = (made!, slot)
        made = nil   // only `held` keeps it, so remove() really removes it
        let deadline = Date().addingTimeInterval(3)
        while Date() < deadline && CGDisplayBounds(id).width == 0 { usleep(50_000) }
        let others = active().filter { $0 != id }.map { CGDisplayBounds($0) }
        let origin = Placement.origin(existing: others, size: CGSize(width: width, height: height))
        var cfg: CGDisplayConfigRef?
        CGBeginDisplayConfiguration(&cfg)
        CGConfigureDisplayOrigin(cfg, id, Int32(origin.x), Int32(origin.y))   // only this display, only its origin
        CGCompleteDisplayConfiguration(cfg, .forSession)
        lastChange = Date()
        let until = Date().addingTimeInterval(3)
        while Date() < until && CGDisplayBounds(id).origin != origin { usleep(50_000) }
        waitHealthy()
        // Only the user's own displays matter: another work screen beside this one is harmless (macOS slides work screens
        // together when one in the middle goes; VM run 14 Nov). His must touch it at a corner at most.
        let his = active().filter { $0 != id && !(CGDisplayVendorNumber($0) == 0x4844 && CGDisplayModelNumber($0) == 0x5653) }.map { CGDisplayBounds($0) }
        if Placement.sharesEdge(CGDisplayBounds(id), with: his) {
            try? remove(id)
            throw VError("macOS placed the work screen beside {user}'s display instead of at its corner; removed it")
        }
        let diff = before.differences(to: main())
        if !diff.isEmpty {
            try? remove(id)
            throw VError("{user}'s main display changed while a work screen was made (\(diff.joined(separator: "; "))); removed it")
        }
        return (id, CGDisplayBounds(id))
    }

    /// Removes one work screen, after the window server is healthy, and waits for it to settle again.
    public static func remove(_ id: CGDirectDisplayID) throws {
        lock.lock(); defer { lock.unlock() }
        guard held[id] != nil else { return }
        waitHealthyPatiently()   // never removed while the window server is slow (up to 10 min, then one anyway)
        DispatchQueue.main.sync { _ = held.removeValue(forKey: id) }   // releasing the object removes the display
        lastChange = Date()
        let deadline = Date().addingTimeInterval(5)
        while Date() < deadline && active().contains(id) { usleep(50_000) }
        waitHealthyPatiently()
    }

    /// Removes every work screen, one at a time. Never all at once.
    public static func removeAll() {
        lock.lock(); let ids = Array(held.keys); lock.unlock()
        for id in ids { try? remove(id) }
    }
}
