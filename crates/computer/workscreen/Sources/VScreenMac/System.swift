// The system side: a virtual display ("the work screen"), the target window and its Space, capture,
// Accessibility targets, input posted to one process, and a guard that watches Toby's own cursor, front app
// and Space.
import AppKit
import ApplicationServices
import CoreGraphics
import CPrivate
import VScreenCore

public struct VError: Error, CustomStringConvertible {
    public let description: String
    public init(_ s: String) { description = s }
}

// MARK: - The work screen (a client of the display holder)

/// One work screen. The display itself lives in the display holder (`heimdall-workscreen-displays`), a small process
/// of its own, so a crash or hang of this helper never takes the displays down with it, and the holder removes them one
/// at a time (the 14 Nov freeze: 48 removed at once). This side only asks for one and lets it go.
public final class WorkScreen {
    public let id: CGDirectDisplayID
    public let size: CGSize
    private var removed = false

    public init() throws {
        let r = try Holder.shared.request(["add": true], timeout: 300)   // slow on purpose while the window server is busy
        guard r["ok"] as? Bool == true, let id = (r["id_display"] as? NSNumber)?.uint32Value else {
            throw VError(r["text"] as? String ?? "the display holder made no work screen")
        }
        self.id = id
        size = CGSize(width: (r["w"] as? NSNumber)?.doubleValue ?? 1280, height: (r["h"] as? NSNumber)?.doubleValue ?? 800)
        // the holder answers once the screen is placed and the window server is healthy again; wait for it to show here
        let deadline = Date().addingTimeInterval(3)
        while Date() < deadline && CGDisplayBounds(id).width == 0 { usleep(50_000) }
    }

    public var bounds: CGRect { CGDisplayBounds(id) }

    /// The part below the work screen's menu bar, in global top-left coordinates.
    public var usable: CGRect {
        let b = bounds
        if let screen = NSScreen.screens.first(where: { ($0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value == id }) {
            let mainH = CGDisplayBounds(CGMainDisplayID()).height
            let vf = screen.visibleFrame
            return CGRect(x: vf.minX, y: mainH - vf.maxY, width: vf.width, height: vf.height)
        }
        return CGRect(x: b.minX, y: b.minY + 40, width: b.width, height: b.height - 40)
    }

    /// Asks the holder to remove it (one at a time, after the window server has settled).
    public func remove() {
        guard !removed else { return }
        removed = true
        _ = try? Holder.shared.request(["remove": id], timeout: 700)
    }

    public static func realDisplays() -> [CGDirectDisplayID] { Displays.active() }
}

/// The display holder as this helper's child: one JSON line each way. If this helper dies, the holder's input closes
/// and it removes its screens one at a time, then exits.
public final class Holder {
    public static let shared = Holder()
    /// Set by the helper's main before the first use: the holder binary and the data folder.
    public static var executable = ""
    public static var dataDir = ""
    private var process: Process?
    private var input: FileHandle?
    private var output: FileHandle?
    private let lock = NSLock()
    private var n = 0
    private var buffer = Data()

    private func start() throws {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: Holder.executable)
        p.arguments = [Holder.dataDir]
        let i = Pipe(), o = Pipe()
        p.standardInput = i; p.standardOutput = o
        p.standardError = FileHandle(forWritingAtPath: Holder.dataDir + "/holder.log") ?? FileHandle.nullDevice
        try p.run()
        process = p; input = i.fileHandleForWriting; output = o.fileHandleForReading
    }

    public var pid: Int32 { process?.processIdentifier ?? 0 }

    /// One request, its answer within `timeout` (an answer saying it timed out otherwise).
    public func request(_ req: [String: Any], timeout: Double) throws -> [String: Any] {
        lock.lock(); defer { lock.unlock() }
        if process == nil || process?.isRunning == false {
            if !FileManager.default.fileExists(atPath: Holder.dataDir + "/holder.log") {
                FileManager.default.createFile(atPath: Holder.dataDir + "/holder.log", contents: nil)
            }
            try start()
        }
        n += 1
        var r = req; r["id"] = "d\(n)"
        var line = try JSONSerialization.data(withJSONObject: r); line.append(0x0A)
        input?.write(line)
        let deadline = Date().addingTimeInterval(timeout)
        let fd = output?.fileDescriptor ?? -1
        while true {
            if let nl = buffer.firstIndex(of: 0x0A) {
                let one = buffer[..<nl]; buffer.removeSubrange(...nl)
                if let d = try? JSONSerialization.jsonObject(with: one) as? [String: Any], d["id"] as? String == "d\(n)" { return d }
                continue
            }
            let left = deadline.timeIntervalSinceNow
            if left <= 0 || fd < 0 { break }
            var p = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
            if poll(&p, 1, Int32(min(left, 5) * 1000)) <= 0 { continue }   // timed wait, never a blocking read
            var chunk = [UInt8](repeating: 0, count: 4096)
            let got = read(fd, &chunk, chunk.count)
            if got <= 0 { return ["ok": false, "text": "the display holder stopped"] }
            buffer.append(contentsOf: chunk[0..<got])
        }
        return ["ok": false, "text": "the display holder did not answer in \(Int(timeout)) s"]
    }

    /// Closes the holder's input: it removes what is left, one at a time, and exits. Waits up to `seconds` for it.
    public func close(waiting seconds: Double) {
        lock.lock(); defer { lock.unlock() }
        try? input?.close()
        let deadline = Date().addingTimeInterval(seconds)
        while process?.isRunning == true && Date() < deadline { usleep(100_000) }
    }
}

// MARK: - Spaces and Toby's state

public enum Spaces {
    static let cid = SLSMainConnectionID()

    public static func of(window: CGWindowID) -> [UInt64] {
        let arr = SLSCopySpacesForWindows(cid, 7, [NSNumber(value: window)] as CFArray) as? [NSNumber] ?? []
        return arr.map { $0.uint64Value }
    }
    /// The Space each display is showing, keyed by display UUID.
    public static func current() -> [String: UInt64] {
        let list = SLSCopyManagedDisplaySpaces(cid) as? [[String: Any]] ?? []
        var out: [String: UInt64] = [:]
        for d in list {
            let uuid = d["Display Identifier"] as? String ?? "?"
            if let cur = d["Current Space"] as? [String: Any], let id = cur["ManagedSpaceID"] as? NSNumber { out[uuid] = id.uint64Value }
        }
        return out
    }
    public static func uuid(of display: CGDirectDisplayID) -> String? {
        guard let u = CGDisplayCreateUUIDFromDisplayID(display)?.takeRetainedValue() else { return nil }
        return CFUUIDCreateString(nil, u) as String?
    }
}

/// Compare the visible desktop and input state before and after every action.
public struct DesktopState: Equatable {
    public var cursor: CGPoint
    public var frontPid: pid_t
    public var frontName: String
    public var mainSpace: UInt64
    public var windows: [String]   // his on-screen windows on real displays: id and frame

    /// The front app, live, from the window server (NSWorkspace goes stale in a process with no app event loop).
    public static func liveFront() -> (pid_t, String) {
        let pid = vsc_front_pid()
        return (pid, NSRunningApplication(processIdentifier: pid)?.localizedName ?? "?")
    }

    public static func protectedFront(_ expected: pid_t) -> Bool {
        let (pid, name) = liveFront()
        guard pid > 0, pid == expected,
              let info = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                                     kCGNullWindowID) as? [[String: Any]] else { return true }
        let frames = info.compactMap { row -> CGRect? in
            guard row[kCGWindowOwnerPID as String] as? pid_t == pid,
                  let bounds = row[kCGWindowBounds as String] as? [String: Any] else { return nil }
            return CGRect(dictionaryRepresentation: bounds as CFDictionary)
        }
        let exePath = NSRunningApplication(processIdentifier: pid)?.executableURL?.path
        return WindowRecovery.protectedFront(name: name, frames: frames, main: CGDisplayBounds(CGMainDisplayID()),
                                             executablePath: exePath)
            || liveFront().0 != expected
    }

    public static func now(ignoring pid: pid_t?, workScreen: CGRect?) -> DesktopState {
        let (frontPid, frontName) = liveFront()
        let mainUUID = Spaces.uuid(of: CGMainDisplayID()) ?? ""
        let info = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
        var wins: [String] = []
        for w in info {
            guard (w[kCGWindowLayer as String] as? Int) == 0,
                  let owner = w[kCGWindowOwnerPID as String] as? pid_t, owner != pid,
                  let b = w[kCGWindowBounds as String] as? [String: Any],
                  let r = CGRect(dictionaryRepresentation: b as CFDictionary) else { continue }
            if let ws = workScreen, ws.intersects(r) { continue }
            wins.append("\(w[kCGWindowNumber as String] ?? 0)@\(Int(r.minX)),\(Int(r.minY)),\(Int(r.width))x\(Int(r.height))")
        }
        return DesktopState(cursor: CGEvent(source: nil)?.location ?? .zero, frontPid: frontPid,
                         frontName: frontName, mainSpace: Spaces.current()[mainUUID] ?? 0, windows: wins.sorted())
    }

    /// Empty when nothing of Toby's changed; otherwise what did.
    public func differences(to b: DesktopState) -> [String] {
        var out: [String] = []
        if hypot(cursor.x - b.cursor.x, cursor.y - b.cursor.y) > 0.5 { out.append("pointer moved \(Int(cursor.x)),\(Int(cursor.y)) → \(Int(b.cursor.x)),\(Int(b.cursor.y))") }
        if frontPid != b.frontPid { out.append("front app \(frontName) → \(b.frontName)") }
        if mainSpace != b.mainSpace { out.append("their Space \(mainSpace) → \(b.mainSpace)") }
        if windows != b.windows {
            let gone = Set(windows).subtracting(b.windows).count, new = Set(b.windows).subtracting(windows).count
            out.append("their windows changed (\(gone) gone or moved, \(new) new or moved)")
        }
        return out
    }
}

// MARK: - The target window

public struct AppWindow {
    public var pid: pid_t
    public var wid: CGWindowID
    public var ax: AXUIElement
    public var appName: String

    public var frame: CGRect {
        let info = CGWindowListCopyWindowInfo([.optionIncludingWindow], wid) as? [[String: Any]] ?? []
        guard let b = info.first?[kCGWindowBounds as String] as? [String: Any],
              let r = CGRect(dictionaryRepresentation: b as CFDictionary) else { return .zero }
        return r
    }
    public var title: String {
        if let t = AX.string(ax, "AXTitle"), !t.isEmpty { return t }
        let info = CGWindowListCopyWindowInfo([.optionIncludingWindow], wid) as? [[String: Any]] ?? []
        return info.first?[kCGWindowName as String] as? String ?? ""
    }
    public var fullScreen: Bool { AX.bool(ax, "AXFullScreen") ?? false }
}

public enum Apps {
    /// Never driven: Heimdall itself and the places where a typed word or click is someone's consent or secret.
    static let refused = ["heimdall", "islands", "system settings", "keychain access", "passwords", "1password", "bitwarden",
                          "proton pass", "wallet", "terminal", "iterm", "iterm2", "ghostty", "warp", "script editor", "automator",
                          "shortcuts", "arsenal", "installer", "disk utility", "loginwindow", "securityagent", "ego lite"]

    public static func isRefused(_ name: String) -> Bool {
        let n = name.lowercased()
        return refused.contains { n == $0 || n.hasPrefix($0 + " ") }
    }

    public static func running(_ name: String) -> NSRunningApplication? {
        let n = name.lowercased()
        let apps = NSWorkspace.shared.runningApplications.filter { $0.activationPolicy != .prohibited }
        return apps.first { $0.localizedName?.lowercased() == n } ?? apps.first { $0.localizedName?.lowercased().hasPrefix(n) == true }
    }

    public static func launch(_ name: String) throws -> NSRunningApplication {
        if let a = running(name) { return a }
        let fm = FileManager.default
        let candidates = ["/Applications/\(name).app", "/System/Applications/\(name).app", NSHomeDirectory() + "/Applications/\(name).app"]
        guard let path = candidates.first(where: { fm.fileExists(atPath: $0) }) else { throw VError("no app called \(name)") }
        let cfg = NSWorkspace.OpenConfiguration()
        cfg.activates = false          // never take Toby's focus
        cfg.addsToRecentItems = false
        let sem = DispatchSemaphore(value: 0)
        var launched: NSRunningApplication?
        NSWorkspace.shared.openApplication(at: URL(fileURLWithPath: path), configuration: cfg) { app, _ in launched = app; sem.signal() }
        _ = sem.wait(timeout: .now() + 15)
        guard let app = launched else { throw VError("\(name) did not start") }
        return app
    }

    /// The app's main window: its largest titled normal window, even on another Space.
    public static func mainWindow(pid: pid_t, titled want: String? = nil, wait seconds: Double = 8) throws -> (CGWindowID, CGRect) {
        let deadline = Date().addingTimeInterval(seconds)
        repeat {
            let info = CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as? [[String: Any]] ?? []
            var best: (CGWindowID, CGRect, Bool)?
            for w in info where (w[kCGWindowOwnerPID as String] as? pid_t) == pid && (w[kCGWindowLayer as String] as? Int) == 0 {
                guard let b = w[kCGWindowBounds as String] as? [String: Any], let r = CGRect(dictionaryRepresentation: b as CFDictionary),
                      r.width >= 300, r.height >= 200, let id = w[kCGWindowNumber as String] as? CGWindowID else { continue }
                let name = (w[kCGWindowName as String] as? String) ?? ""
                if let want, !name.lowercased().contains(want.lowercased()) { continue }
                let titled = !name.isEmpty
                if best == nil || (titled && !best!.2) || (titled == best!.2 && r.width * r.height > best!.1.width * best!.1.height) { best = (id, r, titled) }
            }
            if let b = best { return (b.0, b.1) }
            usleep(200_000)
        } while Date() < deadline
        throw VError("the app has no window")
    }

    /// How many of the app's normal windows, other than `wid`, are on screen now (on any display).
    public static func onScreenWindows(pid: pid_t, besides wid: CGWindowID) -> Int {
        let info = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
        return info.filter { ($0[kCGWindowOwnerPID as String] as? pid_t) == pid && ($0[kCGWindowLayer as String] as? Int) == 0
            && ($0[kCGWindowNumber as String] as? CGWindowID) != wid }.count
    }

    /// The window's Accessibility element; windows on other Spaces are not in AXWindows, so fall back to the
    /// remote-token lookup AltTab uses.
    public static func axWindow(pid: pid_t, wid: CGWindowID) -> AXUIElement? {
        let app = AXUIElementCreateApplication(pid)
        // Asking for the main or focused window hands over a window on another Space, and makes AXWindows list it.
        var candidates: [AXUIElement] = []
        for k in ["AXMainWindow", "AXFocusedWindow"] {
            if let v = AX.copy(app, k), CFGetTypeID(v) == AXUIElementGetTypeID() { candidates.append(v as! AXUIElement) }
        }
        candidates += (AX.copy(app, "AXWindows") as? [AXUIElement]) ?? []
        for w in candidates {
            var id: UInt32 = 0
            if _AXUIElementGetWindow(w, &id) == .success, id == wid { return w }
        }
        let deadline = Date().addingTimeInterval(2)
        for token in UInt64(0)..<6000 {
            if Date() > deadline { break }
            var data = Data(count: 20)
            data.withUnsafeMutableBytes { p in
                p.storeBytes(of: pid, toByteOffset: 0, as: Int32.self)
                p.storeBytes(of: Int32(0), toByteOffset: 4, as: Int32.self)
                p.storeBytes(of: Int32(0x636f636f), toByteOffset: 8, as: Int32.self)
                p.storeBytes(of: token, toByteOffset: 12, as: UInt64.self)
            }
            guard let e = _AXUIElementCreateWithRemoteToken(data as CFData) else { continue }
            var id: UInt32 = 0
            if _AXUIElementGetWindow(e, &id) == .success, id == wid { return e }
        }
        return nil
    }
}

// MARK: - Accessibility helpers

public enum AX {
    public static func copy(_ e: AXUIElement, _ key: String) -> CFTypeRef? {
        var v: CFTypeRef?
        return AXUIElementCopyAttributeValue(e, key as CFString, &v) == .success ? v : nil
    }
    public static func string(_ e: AXUIElement, _ key: String) -> String? { copy(e, key) as? String }
    public static func bool(_ e: AXUIElement, _ key: String) -> Bool? { (copy(e, key) as? NSNumber)?.boolValue }
    @discardableResult
    public static func set(_ e: AXUIElement, _ key: String, _ value: CFTypeRef) -> Bool {
        AXUIElementSetAttributeValue(e, key as CFString, value) == .success
    }
    public static func setFrame(_ e: AXUIElement, _ r: CGRect, restoring: Bool = false) {
        var p = r.origin, s = r.size
        guard restoring || !Session.admission.stopping else { return }
        if let pv = AXValueCreate(.cgPoint, &p) { set(e, "AXPosition", pv) }
        guard restoring || !Session.admission.stopping else { return }
        if let sv = AXValueCreate(.cgSize, &s) { set(e, "AXSize", sv) }
        guard restoring || !Session.admission.stopping else { return }
        if let pv = AXValueCreate(.cgPoint, &p) { set(e, "AXPosition", pv) }   // again: a size change can nudge it
    }
    static func point(_ v: CFTypeRef?) -> CGPoint? {
        guard let v, CFGetTypeID(v) == AXValueGetTypeID() else { return nil }
        var p = CGPoint.zero
        return AXValueGetValue(v as! AXValue, .cgPoint, &p) ? p : nil
    }
    static func size(_ v: CFTypeRef?) -> CGSize? {
        guard let v, CFGetTypeID(v) == AXValueGetTypeID() else { return nil }
        var s = CGSize.zero
        return AXValueGetValue(v as! AXValue, .cgSize, &s) ? s : nil
    }

    /// Electron and Chromium build their web tree only for an assistive app that asks.
    public static func wake(pid: pid_t) {
        let app = AXUIElementCreateApplication(pid)
        set(app, "AXManualAccessibility", kCFBooleanTrue)
    }

    static let keys = ["AXRole", "AXSubrole", "AXTitle", "AXDescription", "AXValue", "AXPlaceholderValue",
                       "AXPosition", "AXSize", "AXChildren", "AXEnabled"] as CFArray

    struct Element: Equatable {
        let ax: AXUIElement
        static func == (lhs: Element, rhs: Element) -> Bool { CFEqual(lhs.ax, rhs.ax) }
    }

    /// Keep the underlying elements alongside the raw targets for the pre-input check.
    static func inputState(_ w: AppWindow, frame: CGRect, budget: Int = 6000, seconds: Double = 3) -> InputState<Element> {
        var verified = true
        let window = w.ax, origin = frame.origin
        var elements: [Element] = []
        var out: [Target] = []
        var count = 0
        let deadline = Date().addingTimeInterval(seconds)
        AXUIElementSetMessagingTimeout(window, 0.5)

        // returns the subtree's visible text, for controls whose name is their content
        @discardableResult
        func walk(_ e: AXUIElement, _ depth: Int) -> String {
            count += 1
            if count > budget || depth > 80 || Date() > deadline { verified = false; return "" }
            var raw: CFArray?
            guard AXUIElementCopyMultipleAttributeValues(e, keys, AXCopyMultipleAttributeOptions(rawValue: 0), &raw) == .success,
                  let vals = raw as? [Any], vals.count == 10 else { verified = false; return "" }
            func s(_ i: Int) -> String? { vals[i] as? String }
            let role = s(0) ?? "", sub = s(1)
            let kids = (vals[8] as? [AXUIElement]) ?? []
            var childText = ""
            for k in kids {
                let t = walk(k, depth + 1)
                if childText.count < 80, !t.isEmpty { childText += (childText.isEmpty ? "" : " ") + t }
            }
            let valueStr: String? = {
                if let v = vals[4] as? String { return v }
                if let n = vals[4] as? NSNumber, role == "AXCheckBox" || role == "AXRadioButton" || role == "AXSwitch" { return n.intValue == 0 ? "off" : "on" }
                return nil
            }()
            if role == "AXStaticText" { return Labels.clean(valueStr ?? s(2) ?? "", max: 80) }
            if role == "AXImage" { return "" }
            var kindOpt = Labels.kind(role: role, subrole: sub)
            let pOpt = AX.point(vals[6] as CFTypeRef), szOpt = AX.size(vals[7] as CFTypeRef)
            // Web apps draw icon buttons as plain square groups whose name is hidden text inside
            // (Discord's server rail): number those too.
            if kindOpt == nil, role == "AXGroup", let z = szOpt, Labels.isIconSized(z), !childText.isEmpty { kindOpt = "icon" }
            guard let kind = kindOpt, let p = pOpt, let sz = szOpt else { return childText }
            if let en = vals[9] as? NSNumber, !en.boolValue { return childText }
            var label = [s(2), s(3)].compactMap { $0 }.first { !Labels.clean($0).isEmpty } ?? ""
            if label.isEmpty, kind == "field" { label = s(5) ?? "" }
            if label.isEmpty { label = childText }
            let frame = CGRect(x: p.x - origin.x, y: p.y - origin.y, width: sz.width, height: sz.height)
            let value: String? = (kind == "field" || kind == "checkbox" || kind == "radio" || kind == "tab") ? valueStr : nil   // never a password's
            elements.append(Element(ax: e))
            out.append(Target(kind: kind, label: label, frame: frame, value: value))
            return kind == "row" || kind == "item" ? childText : (label.isEmpty ? childText : label)
        }
        walk(window, 0)
        let title = w.title
        let app = AXUIElementCreateApplication(w.pid)
        var raw: CFTypeRef?
        let result = AXUIElementCopyAttributeValue(app, "AXFocusedUIElement" as CFString, &raw)
        let focused: Element?
        if result == .noValue {
            focused = nil
        } else if result == .success, let raw, CFGetTypeID(raw) == AXUIElementGetTypeID() {
            focused = Element(ax: raw as! AXUIElement)
        } else {
            verified = false
            focused = nil
        }
        return InputState(frame: frame, title: title, targets: out, elements: elements,
                          focus: focused.flatMap { focusInfo($0.ax) }, focusedElement: focused, verified: verified)
    }

    /// A password field's text is never read.
    private static func focusInfo(_ e: AXUIElement) -> Focus? {
        let role = string(e, "AXRole") ?? ""
        guard let kind = Labels.kind(role: role, subrole: string(e, "AXSubrole")) else { return nil }
        let label = [string(e, "AXTitle"), string(e, "AXDescription"), string(e, "AXPlaceholderValue")].compactMap { $0 }.first { !$0.isEmpty } ?? ""
        let value = kind == "field" ? string(e, "AXValue").map { Labels.clean($0, max: 200) } : nil
        return Focus(kind: kind, label: Labels.clean(label, max: 60), value: value)
    }
}

// MARK: - Seeing

public enum Capture {
    /// The window's own pixels from the window server, whatever covers it.
    public static func window(_ wid: CGWindowID) -> CGImage? {
        var id = wid
        let opts: UInt32 = (1 << 11) | (1 << 9)   // ignore the global clip shape | nominal resolution
        guard !Session.admission.stopping, let arr = SLSHWCaptureWindowList(SLSMainConnectionID(), &id, 1, opts) as? [CGImage] else { return nil }
        return arr.first
    }

    /// Cheap fingerprint of the picture, to say whether anything moved.
    public static func fingerprint(_ img: CGImage) -> Int {
        let w = 48, h = 30
        guard let ctx = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                                  space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return 0 }
        ctx.interpolationQuality = .low
        ctx.draw(img, in: CGRect(x: 0, y: 0, width: w, height: h))
        guard let d = ctx.data else { return 0 }
        let bytes = UnsafeBufferPointer(start: d.assumingMemoryBound(to: UInt8.self), count: w * h * 4)
        var hasher = Hasher()
        for b in bytes { hasher.combine(b >> 4) }   // ignore tiny colour noise
        return hasher.finalize()
    }

    /// Scales the picture and draws each target's number at its top-left; writes a JPEG.
    public static func annotated(_ img: CGImage, targets: [Target], mapping: Mapping, to path: String) throws {
        let size = mapping.imageSize
        let w = Int(size.width), h = Int(size.height)
        guard let ctx = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0,
                                  space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { throw VError("no context") }
        ctx.interpolationQuality = .high
        ctx.draw(img, in: CGRect(x: 0, y: 0, width: w, height: h))
        let ns = NSGraphicsContext(cgContext: ctx, flipped: false)
        NSGraphicsContext.saveGraphicsState(); NSGraphicsContext.current = ns
        let font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .bold)
        for t in targets {
            let p = mapping.toImage(t.frame.origin)
            let text = "\(t.id)" as NSString
            let attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: NSColor.black]
            let ts = text.size(withAttributes: attrs)
            let box = CGRect(x: max(0, p.x - 2), y: CGFloat(h) - max(0, p.y - 2) - ts.height - 1, width: ts.width + 5, height: ts.height + 1)
            NSColor(calibratedRed: 1, green: 0.84, blue: 0.1, alpha: 0.92).setFill()
            NSBezierPath(roundedRect: box, xRadius: 3, yRadius: 3).fill()
            text.draw(at: CGPoint(x: box.minX + 2.5, y: box.minY + 0.5), withAttributes: attrs)
        }
        NSGraphicsContext.restoreGraphicsState()
        guard let out = ctx.makeImage() else { throw VError("no image") }
        let rep = NSBitmapImageRep(cgImage: out)
        guard let data = rep.representation(using: .jpeg, properties: [.compressionFactor: 0.72]) else { throw VError("no jpeg") }
        try data.write(to: URL(fileURLWithPath: path))
    }
}

// MARK: - Acting: events posted to one process, never the global pointer

public enum Input {
    /// `sky` posts through SkyLight's SLEventPostToPid (what Cua found Chromium accepts); `cg` through the public
    /// CGEventPostToPid. Both go to the one process; neither moves the pointer.
    public static var poster = ProcessInfo.processInfo.environment["VSC_POST"] ?? "sky"
    static let source = CGEventSource(stateID: .privateState)   // never mixes in Toby's held modifiers

    static func post(_ e: CGEvent, _ pid: pid_t) {
        guard !Session.admission.stopping else { return }
        if poster == "cg" { e.postToPid(pid) } else { SLEventPostToPid(pid, e) }
    }

    static func mouse(_ type: CGEventType, at global: CGPoint, window: CGWindowID, frame: CGRect, clicks: Int, button: CGMouseButton = .left) -> CGEvent? {
        // Build it as AppKit would, so the window number and window-local point fields are filled in.
        let nsType: NSEvent.EventType
        switch type {
        case .leftMouseDown: nsType = .leftMouseDown
        case .leftMouseUp: nsType = .leftMouseUp
        case .rightMouseDown: nsType = .rightMouseDown
        case .rightMouseUp: nsType = .rightMouseUp
        default: nsType = .mouseMoved
        }
        let mode = ProcessInfo.processInfo.environment["VSC_MOUSE"] ?? "nsflip"
        // nsflip: AppKit turns this point into the event's location by flipping it against the main screen's
        // height, and the receiving app reads that location as window-local (top-left) because the event carries
        // the window number (field 51) and the window-local marker (field 52). So hand AppKit the flipped
        // window-local point and never touch `location` afterwards (setting it drops the marker).
        let mainH = CGDisplayBounds(CGMainDisplayID()).height
        let local = mode == "nsflip"
            ? CGPoint(x: global.x - frame.minX, y: mainH - (global.y - frame.minY))
            : CGPoint(x: global.x - frame.minX, y: frame.height - (global.y - frame.minY))
        let ns = NSEvent.mouseEvent(with: nsType, location: local, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                                    windowNumber: Int(window), context: nil, eventNumber: 0, clickCount: clicks,
                                    pressure: (type == .leftMouseDown || type == .rightMouseDown) ? 1 : 0)
        let e = (mode.hasPrefix("cg") || mode == "local51" ? nil : ns?.cgEvent) ?? CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: global, mouseButton: button)
        guard let e else { return nil }
        if mode == "local52" {
            // An AppKit-built event carries the window number (field 51) and a marker (field 52) that makes the
            // receiving app read `location` as a point in the window, top-left origin.
            e.location = CGPoint(x: global.x - frame.minX, y: global.y - frame.minY)
        } else if mode == "cg51" || mode == "local51" {
            e.setIntegerValueField(CGEventField(rawValue: 51)!, value: Int64(window))
            if mode == "local51" { e.location = CGPoint(x: global.x - frame.minX, y: global.y - frame.minY) }
            else { e.location = global }
        } else if mode != "nsraw" && mode != "nsflip" { e.location = global }
        if mode != "nsflip" {
            e.setIntegerValueField(.mouseEventClickState, value: Int64(clicks))
            e.setIntegerValueField(CGEventField(rawValue: 91)!, value: Int64(window))   // window under the pointer
            e.setIntegerValueField(CGEventField(rawValue: 92)!, value: Int64(window))   // ... that can handle it
        }
        return e
    }

    /// How the window is told it may take a click without its app coming to the front:
    /// `records` makes it the app's key window through the window server (yabai's make-key-window records, without
    /// the set-front-process call that would take Toby's keyboard); `appkit` tells the app it was activated;
    /// `both`; `none`.
    public static var primer = ProcessInfo.processInfo.environment["VSC_PRIMER"] ?? "appkit"

    public static func prime(pid: pid_t, window: CGWindowID) {
        if primer == "records" || primer == "both" {
            var psn = ProcessSerialNumber()
            if vsc_psn_for_pid(pid, &psn) == 0 {
                var wid = window
                for kind: UInt8 in [0x01, 0x02] {
                    var bytes = [UInt8](repeating: 0, count: 0xf8)
                    bytes[0x04] = 0xf8; bytes[0x08] = kind; bytes[0x3a] = 0x10
                    withUnsafeBytes(of: &wid) { w in for i in 0..<4 { bytes[0x3c + i] = w[i] } }
                    for i in 0x20..<0x30 { bytes[i] = 0xff }
                    guard !Session.admission.stopping else { return }
                    _ = SLPSPostEventRecordTo(&psn, &bytes)
                }
            }
        }
        if primer == "appkit" || primer == "both" {
            if let e = NSEvent.otherEvent(with: .appKitDefined, location: .zero, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                                          windowNumber: Int(window), context: nil, subtype: 1, data1: 0, data2: 0)?.cgEvent { post(e, pid) }
        }
        usleep(30_000)
    }

    public static func click(pid: pid_t, window: CGWindowID, frame: CGRect, at global: CGPoint, count: Int, right: Bool) {
        prime(pid: pid, window: window)
        if let m = mouse(.mouseMoved, at: global, window: window, frame: frame, clicks: 0) { post(m, pid) }
        usleep(30_000)
        for n in 1...max(1, count) {
            guard !Session.admission.stopping else { return }
            let (d, u): (CGEventType, CGEventType) = right ? (.rightMouseDown, .rightMouseUp) : (.leftMouseDown, .leftMouseUp)
            if let e = mouse(d, at: global, window: window, frame: frame, clicks: n, button: right ? .right : .left) { post(e, pid) }
            usleep(40_000)
            if let e = mouse(u, at: global, window: window, frame: frame, clicks: n, button: right ? .right : .left) { post(e, pid) }
            usleep(60_000)
        }
    }

    public static func type(pid: pid_t, window: CGWindowID, text: String) {
        prime(pid: pid, window: window)
        // Control characters never reach the app: U+0003 is Enter to AppKit (it would send), a tab moves focus unchecked.
        let clean = String(String.UnicodeScalarView(text.unicodeScalars.filter { !CharacterSet.controlCharacters.contains($0)
            && $0.value != 0x2028 && $0.value != 0x2029 }))
        let units = Array(clean.utf16)
        var i = 0
        while i < units.count {
            guard !Session.admission.stopping else { return }
            // one character (or surrogate pair) per key event: Chromium reads only the first of a longer string
            var n = 1
            if UTF16.isLeadSurrogate(units[i]), i + 1 < units.count { n = 2 }
            let chunk = Array(units[i..<(i + n)])
            for down in [true, false] {
                guard let e = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: down) else { continue }
                e.flags = []
                chunk.withUnsafeBufferPointer { e.keyboardSetUnicodeString(stringLength: n, unicodeString: $0.baseAddress) }
                post(e, pid)
            }
            usleep(8_000)
            i += n
        }
    }

    public static func key(pid: pid_t, window: CGWindowID, combo: Keys.Combo) {
        prime(pid: pid, window: window)
        for down in [true, false] {
            guard let e = CGEvent(keyboardEventSource: source, virtualKey: combo.code, keyDown: down) else { continue }
            e.flags = combo.flags
            post(e, pid)
            usleep(20_000)
        }
    }

    public static func scroll(pid: pid_t, window: CGWindowID, frame: CGRect, at global: CGPoint, lines: Int32) {
        if let m = mouse(.mouseMoved, at: global, window: window, frame: frame, clicks: 0) { post(m, pid) }
        for _ in 0..<abs(lines) {
            guard !Session.admission.stopping else { return }
            guard let e = CGEvent(scrollWheelEvent2Source: source, units: .line, wheelCount: 1, wheel1: lines > 0 ? 1 : -1, wheel2: 0, wheel3: 0) else { continue }
            e.location = global
            e.setIntegerValueField(CGEventField(rawValue: 91)!, value: Int64(window))
            e.setIntegerValueField(CGEventField(rawValue: 92)!, value: Int64(window))
            post(e, pid)
            usleep(15_000)
        }
    }
}
