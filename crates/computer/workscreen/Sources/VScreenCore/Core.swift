// Pure logic for the virtual-screen controller: targets, what changed, key names, coordinates, verbs.
// Nothing here touches the system, so all of it is unit-tested.
import Foundation
import CoreGraphics

/// One thing the agent can point at: a numbered, named control inside the controlled window.
public struct Target: Equatable {
    public var id: Int
    public var kind: String      // button, link, field, checkbox, tab, item, ...
    public var label: String
    public var frame: CGRect     // in window points, origin top-left of the window
    public var value: String?    // a field's text, a checkbox's state

    public init(id: Int = 0, kind: String, label: String, frame: CGRect, value: String? = nil) {
        self.id = id; self.kind = kind; self.label = label; self.frame = frame; self.value = value
    }

    public var center: CGPoint { CGPoint(x: frame.midX, y: frame.midY) }

    /// One short line for the agent: `7 link "chat (text channel)"`.
    public var line: String {
        var s = "\(id) \(kind) \"\(label)\""
        if let v = value, !v.isEmpty { s += " = \"\(Labels.clip(v, 40))\"" }
        return s
    }
    /// Identity across two looks, ignoring numbering and small moves.
    public var key: String { "\(kind)|\(label)" }
}

public enum Labels {
    /// Collapses whitespace, drops zero-width and object-replacement characters, clips.
    public static func clean(_ raw: String, max: Int = 60) -> String {
        let dropped = raw.unicodeScalars.filter { s in
            !(s.value == 0x200B || s.value == 0x200C || s.value == 0x200D || s.value == 0xFEFF || s.value == 0xFFFC)
        }
        let joined = String(String.UnicodeScalarView(dropped))
            .components(separatedBy: .whitespacesAndNewlines).filter { !$0.isEmpty }.joined(separator: " ")
        return clip(joined, max)
    }
    public static func clip(_ s: String, _ max: Int) -> String {
        s.count <= max ? s : String(s.prefix(max - 1)) + "…"
    }

    /// A square-ish 24–80 pt box: the size of an icon button.
    public static func isIconSized(_ z: CGSize) -> Bool {
        z.width >= 24 && z.width <= 80 && z.height >= 24 && z.height <= 80 && abs(z.width - z.height) <= 12
    }

    /// AX role → the short kind word the agent sees. nil means the role is never a target on its own.
    public static func kind(role: String, subrole: String?) -> String? {
        if subrole == "AXSecureTextField" || role == "AXSecureTextField" { return "password" }
        switch role {
        case "AXButton", "AXMenuButton": return "button"
        case "AXLink": return "link"
        case "AXTextField", "AXTextArea", "AXComboBox", "AXSearchField": return "field"
        case "AXCheckBox", "AXSwitch", "AXToggle": return "checkbox"
        case "AXRadioButton": return subrole == "AXTabButton" ? "tab" : "radio"
        case "AXTab": return "tab"
        case "AXPopUpButton": return "popup"
        case "AXMenuItem": return "item"
        case "AXSlider", "AXIncrementor": return "slider"
        case "AXDisclosureTriangle": return "toggle"
        case "AXRow", "AXCell", "AXOutlineRow": return "row"
        case "AXTreeItem", "AXListItem": return "item"
        default: return nil
        }
    }
}

public enum Targets {
    /// Numbers raw candidates for the agent: drops ones outside the window or too small, merges a control
    /// with a same-labelled one inside it, orders top-to-bottom then left-to-right, caps the count.
    public static func build(_ raw: [Target], window: CGSize, cap: Int = 80) -> [Target] {
        let bounds = CGRect(origin: .zero, size: window)
        var kept: [Target] = []
        for var t in raw {
            t.label = Labels.clean(t.label)
            guard !t.label.isEmpty || t.kind == "field" || t.kind == "password" else { continue }
            guard t.frame.width >= 4, t.frame.height >= 4 else { continue }
            let visible = t.frame.intersection(bounds)
            guard !visible.isNull, visible.width * visible.height >= 0.5 * t.frame.width * t.frame.height else { continue }
            if let i = kept.firstIndex(where: { $0.label == t.label && overlap($0.frame, t.frame) > 0.6 }) {
                // keep the larger one (the pressable outer control); text fields win over their own text
                if t.frame.width * t.frame.height > kept[i].frame.width * kept[i].frame.height || t.kind == "field" { kept[i] = t }
                continue
            }
            kept.append(t)
        }
        kept.sort { a, b in
            let rowA = (a.frame.minY / 12).rounded(.down), rowB = (b.frame.minY / 12).rounded(.down)
            return rowA != rowB ? rowA < rowB : a.frame.minX < b.frame.minX
        }
        if kept.count > cap {
            // keep fields and the first `cap` by reading order, so the composer is never cut
            // fields and password fields are never cut (Heimdall refuses a window with a password field: it must see it)
            let fields = kept.filter { $0.kind == "field" || $0.kind == "password" }
            var rest = kept.filter { $0.kind != "field" && $0.kind != "password" }
            rest = Array(rest.prefix(max(0, cap - fields.count)))
            kept = (rest + fields).sorted { a, b in
                let rowA = (a.frame.minY / 12).rounded(.down), rowB = (b.frame.minY / 12).rounded(.down)
                return rowA != rowB ? rowA < rowB : a.frame.minX < b.frame.minX
            }
        }
        for i in kept.indices { kept[i].id = i + 1 }
        return kept
    }

    /// Keeps each control's number from the previous look, so "click 7" still means the same control after the
    /// screen changed; controls seen for the first time get numbers after the highest one used so far.
    public static func keepNumbers(previous: [Target], next: [Target]) -> [Target] {
        var byKey: [String: [Int]] = [:]
        for t in previous { byKey[t.key, default: []].append(t.id) }
        var used = Set<Int>(), out = next
        for i in out.indices {
            if var ids = byKey[out[i].key], !ids.isEmpty {
                let id = ids.removeFirst(); byKey[out[i].key] = ids
                out[i].id = id; used.insert(id)
            } else { out[i].id = 0 }
        }
        var nextID = max(previous.map(\.id).max() ?? 0, used.max() ?? 0) + 1
        for i in out.indices where out[i].id == 0 { out[i].id = nextID; nextID += 1 }
        return out
    }

    /// Fraction of the smaller rect covered by the intersection.
    public static func overlap(_ a: CGRect, _ b: CGRect) -> CGFloat {
        let i = a.intersection(b)
        guard !i.isNull else { return 0 }
        let small = min(a.width * a.height, b.width * b.height)
        return small > 0 ? (i.width * i.height) / small : 0
    }
}

/// The focused control.
public struct Focus: Equatable {
    public var kind: String
    public var label: String
    public var value: String?
    public init(kind: String, label: String, value: String?) { self.kind = kind; self.label = label; self.value = value }
    public var phrase: String {
        var s = "\(kind) \"\(label)\""
        if let v = value, kind == "field" { s += " = \"\(Labels.clip(v, 60))\"" }
        return s
    }
}

/// What the agent is told after an action.
public struct Look: Equatable {
    public var title: String
    public var focus: String?          // "field \"Message #chat\" = \"hi\""
    public var targets: [Target]
    public var imageHash: Int
    public init(title: String, focus: String?, targets: [Target], imageHash: Int) {
        self.title = title; self.focus = focus; self.targets = targets; self.imageHash = imageHash
    }
}

public enum Changes {
    /// A few short lines: title, focus, targets that appeared or went, values that changed, pixels.
    public static func describe(before: Look, after: Look, maxNames: Int = 6) -> [String] {
        var out: [String] = []
        if before.title != after.title { out.append("title: \"\(before.title)\" → \"\(after.title)\"") }
        if before.focus != after.focus { out.append("focus: \(after.focus ?? "none")") }
        let oldKeys = Set(before.targets.map(\.key)), newKeys = Set(after.targets.map(\.key))
        let appeared = after.targets.filter { !oldKeys.contains($0.key) }
        let gone = before.targets.filter { !newKeys.contains($0.key) }
        if !appeared.isEmpty {
            out.append("new: " + appeared.prefix(maxNames).map { "\($0.id) \($0.kind) \"\(Labels.clip($0.label, 30))\"" }.joined(separator: ", ")
                       + (appeared.count > maxNames ? " (+\(appeared.count - maxNames) more)" : ""))
        }
        if !gone.isEmpty {
            out.append("gone: " + gone.prefix(maxNames).map { "\"\(Labels.clip($0.label, 30))\"" }.joined(separator: ", ")
                       + (gone.count > maxNames ? " (+\(gone.count - maxNames) more)" : ""))
        }
        let oldValues = Dictionary(before.targets.map { ($0.key, $0.value ?? "") }, uniquingKeysWith: { a, _ in a })
        for t in after.targets where oldKeys.contains(t.key) {
            if let old = oldValues[t.key], old != (t.value ?? "") {
                out.append("\(t.id) \(t.kind) \"\(Labels.clip(t.label, 30))\" now \"\(Labels.clip(t.value ?? "", 40))\"")
            }
        }
        if out.isEmpty { out.append(before.imageHash == after.imageHash ? "nothing changed on screen" : "the picture changed; no control was added or removed") }
        return out
    }
}

/// Key names → macOS virtual key codes and modifier flags.
public enum Keys {
    public struct Combo: Equatable { public var code: UInt16; public var flags: CGEventFlags
        public static func == (a: Combo, b: Combo) -> Bool { a.code == b.code && a.flags.rawValue == b.flags.rawValue } }

    static let codes: [String: UInt16] = [
        "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11, "q": 12, "w": 13,
        "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19, "3": 20, "4": 21, "6": 22, "5": 23, "=": 24, "9": 25,
        "7": 26, "-": 27, "8": 28, "0": 29, "]": 30, "o": 31, "u": 32, "[": 33, "i": 34, "p": 35, "l": 37, "j": 38,
        "'": 39, "k": 40, ";": 41, "\\": 42, ",": 43, "/": 44, "n": 45, "m": 46, ".": 47, "`": 50,
        "return": 36, "enter": 36, "tab": 48, "space": 49, "delete": 51, "backspace": 51, "escape": 53, "esc": 53,
        "forwarddelete": 117, "home": 115, "end": 119, "pageup": 116, "pagedown": 121,
        "left": 123, "right": 124, "down": 125, "up": 126,
        "f1": 122, "f2": 120, "f3": 99, "f4": 118, "f5": 96, "f6": 97, "f7": 98, "f8": 100,
    ]

    /// "cmd+shift+k", "Return", "esc" → the combo; nil for an unknown name.
    public static func parse(_ spec: String) -> Combo? {
        let parts = spec.lowercased().split(separator: "+").map { $0.trimmingCharacters(in: .whitespaces) }
        guard let last = parts.last, !last.isEmpty else { return nil }
        var flags: CGEventFlags = []
        for m in parts.dropLast() {
            switch m {
            case "cmd", "command", "⌘": flags.insert(.maskCommand)
            case "shift", "⇧": flags.insert(.maskShift)
            case "alt", "opt", "option", "⌥": flags.insert(.maskAlternate)
            case "ctrl", "control", "⌃": flags.insert(.maskControl)
            default: return nil
            }
        }
        guard let code = codes[last] else { return nil }
        if [123, 124, 125, 126, 115, 119, 116, 121, 117].contains(code) { flags.insert(.maskNumericPad); flags.insert(.maskSecondaryFn) }
        return Combo(code: code, flags: flags)
    }
}

/// Image pixels ↔ window points. The picture is the window scaled by `scale` (≤ 1).
public struct Mapping: Equatable {
    public var windowSize: CGSize
    public var scale: CGFloat
    public init(windowSize: CGSize, maxWidth: CGFloat) {
        self.windowSize = windowSize
        self.scale = min(1, maxWidth / max(1, windowSize.width))
    }
    public var imageSize: CGSize { CGSize(width: (windowSize.width * scale).rounded(), height: (windowSize.height * scale).rounded()) }
    public func toWindow(_ p: CGPoint) -> CGPoint { CGPoint(x: p.x / scale, y: p.y / scale) }
    public func toImage(_ p: CGPoint) -> CGPoint { CGPoint(x: p.x * scale, y: p.y * scale) }
    public func contains(imagePoint p: CGPoint) -> Bool { p.x >= 0 && p.y >= 0 && p.x < imageSize.width && p.y < imageSize.height }
}

public struct VerbError: Error, Equatable, ExpressibleByStringInterpolation, CustomStringConvertible {
    public let message: String
    public init(_ m: String) { message = m }
    public init(stringLiteral m: String) { message = m }
    public init(stringInterpolation i: DefaultStringInterpolation) { message = String(stringInterpolation: i) }
    public var description: String { message }
}

/// The verbs the agent has, parsed from the command line.
public enum Verb: Equatable {
    case open(app: String, window: String?)
    case inspect(pid: Int32, app: String)
    case rollbackInspection(UUID)
    case see
    case click(target: Int?, point: CGPoint?, count: Int, right: Bool)
    case type(text: String)
    case key(combo: String)
    case scroll(target: Int?, point: CGPoint?, direction: String, amount: Int)
    case done
    case status

    public static let usage = """
    vsc open <App> [--window <title words>]   put the app's window on the work screen
    vsc see                   picture + numbered targets
    vsc click <n> | <x> <y>   click target n, or a point in the picture (add --double / --right)
    vsc type "<text>"         type into whatever has focus (no Return)
    vsc key <combo>           return, esc, tab, up, cmd+k, shift+tab ...
    vsc scroll [n | x y] up|down  scroll the list under target n or the point (5 lines)
    vsc done                  put the window back and remove the work screen
    """

    public static func parse(_ given: [String]) -> Result<Verb, VerbError> {
        var args = given
        // a whole command passed as one quoted argument: "click 12"
        if let first = args.first, let sp = first.firstIndex(where: { $0 == " " }) {
            args = [String(first[..<sp])] + first[first.index(after: sp)...].split(separator: " ", omittingEmptySubsequences: true).map(String.init) + args.dropFirst()
            if args.first?.lowercased() == "type" { args = ["type", String(first[first.index(after: sp)...])] + given.dropFirst() }
        }
        guard let head = args.first?.lowercased() else { return .failure(VerbError(usage)) }
        var rest = Array(args.dropFirst())
        let double = rest.contains("--double"), right = rest.contains("--right")
        rest.removeAll { $0 == "--double" || $0 == "--right" }
        switch head {
        case "rollback-inspection":
            guard rest.count == 1, let token = UUID(uuidString: rest[0]) else {
                return .failure("missing inspection token")
            }
            return .success(.rollbackInspection(token))
        case "inspect":
            guard rest.count == 2, let pid = Int32(rest[0]), pid > 0, !rest[1].isEmpty else {
                return .failure("inspect needs a running process and its name")
            }
            return .success(.inspect(pid: pid, app: rest[1]))
        case "open":
            var window: String?
            if let i = rest.firstIndex(of: "--window") {
                window = rest.count > i + 1 ? rest[(i + 1)...].joined(separator: " ") : nil
                rest = Array(rest[..<i])
            }
            let app = rest.joined(separator: " ")
            return app.isEmpty ? .failure("open needs an app name") : .success(.open(app: app, window: window))
        case "see", "look": return .success(.see)
        case "done", "close": return .success(.done)
        case "status": return .success(.status)
        case "click":
            if rest.count == 1, let n = Int(rest[0]) { return .success(.click(target: n, point: nil, count: double ? 2 : 1, right: right)) }
            if rest.count == 2, let x = Double(rest[0]), let y = Double(rest[1]), x.isFinite, y.isFinite {
                return .success(.click(target: nil, point: CGPoint(x: x, y: y), count: double ? 2 : 1, right: right))
            }
            return .failure("click needs a target number or x y")
        case "type":
            let text = rest.joined(separator: " ")
            return text.isEmpty ? .failure("type needs text") : .success(.type(text: text))
        case "key":
            guard rest.count == 1 else { return .failure("key needs one combo, like return or cmd+k") }
            return Keys.parse(rest[0]) == nil ? .failure("unknown key \"\(rest[0])\"") : .success(.key(combo: rest[0]))
        case "scroll":
            var dir = "down"; let amount = 5
            var nums: [Double] = []
            for r in rest {
                if r == "up" || r == "down" { dir = r } else if let d = Double(r) { nums.append(d) }
            }
            switch nums.count {
            case 0: return .success(.scroll(target: nil, point: nil, direction: dir, amount: amount))
            case 1:
                guard let n = Int(exactly: nums[0].rounded()), n > 0, n < 10_000 else { return .failure("scroll target must be a number like 4") }
                return .success(.scroll(target: n, point: nil, direction: dir, amount: amount))
            case 2:
                guard nums.allSatisfy(\.isFinite) else { return .failure("scroll point must be two numbers") }
                return .success(.scroll(target: nil, point: CGPoint(x: nums[0], y: nums[1]), direction: dir, amount: amount))
            default: return .failure("scroll <n|x y> up|down")
            }
        default: return .failure(VerbError("unknown verb \"\(head)\"\n" + usage))
        }
    }
}

/// Where the work screen goes: diagonally off the top-right corner of everything Toby has, touching only at a
/// corner, so his pointer can reach it only by running exactly into that corner.
public enum Placement {
    /// True when the work screen shares more than a corner point with any of Toby's displays.
    public static func sharesEdge(_ work: CGRect, with existing: [CGRect]) -> Bool {
        existing.contains { r in
            let i = r.insetBy(dx: -0.5, dy: -0.5).intersection(work)
            return !i.isNull && (i.width > 1 || i.height > 1)
        }
    }

    public static func origin(existing: [CGRect], size: CGSize) -> CGPoint {
        let union = existing.reduce(CGRect.null) { $0.union($1) }
        guard !union.isNull else { return .zero }
        return CGPoint(x: union.maxX, y: union.minY - size.height)
    }
}

// MARK: - Safety (after the 14 Nov 10:15 freeze: 48 virtual displays removed at once froze the window server)

public enum Limits {
    /// Work screens alive at once (Toby, 14 Nov 11:00: "five screens at the same time maximum … when there is six
    /// tasks that require a screen, then it's just going to wait for one of them to finish").
    public static let maxScreens = 5
    /// How long a sixth `open` waits for a free screen before it says so.
    public static let admissionWait: Double = 600
    /// At least this long between two display changes, after the window server has answered quickly again.
    public static let settle: Double = 1.0
    /// A window-server round trip slower than this is "not healthy yet".
    public static let healthyMs: Double = 250
}

/// Who gets a screen: first come, first served, at most `capacity` at once. A request waits in line until a screen is
/// free or its time runs out. Pure (no displays), so it is unit-tested.
public final class Admission {
    public let capacity: Int
    private var holders = Set<String>()
    private var line: [String] = []
    private let cond = NSCondition()
    private var stopped = false

    public var stopping: Bool {
        cond.lock(); defer { cond.unlock() }
        return stopped
    }

    public func shutdown() {
        cond.lock(); defer { cond.unlock() }
        stopped = true
        cond.broadcast()
    }

    public init(capacity: Int) { self.capacity = capacity }

    /// Blocks until `key` holds a screen (true) or `timeout` passes (false). A key that already holds one gets it at once.
    public func acquire(_ key: String, timeout: Double) -> Bool {
        cond.lock(); defer { cond.unlock() }
        guard !stopped else { return false }
        if holders.contains(key) { return true }
        line.append(key)
        let deadline = Date().addingTimeInterval(timeout)
        while stopped || !(holders.count < capacity && line.first == key) {
            if stopped || !cond.wait(until: deadline) {
                line.removeAll { $0 == key }
                cond.broadcast()
                return false
            }
        }
        line.removeFirst()
        holders.insert(key)
        cond.broadcast()
        return true
    }

    public func release(_ key: String) {
        cond.lock(); holders.remove(key); cond.broadcast(); cond.unlock()
    }

    public var state: (holding: Int, waiting: Int) {
        cond.lock(); defer { cond.unlock() }
        return (holders.count, line.count)
    }
}

/// Toby's main display as it must stay: checked before and after every step; any difference aborts.
public struct MainDisplay: Equatable, Codable {
    public var id: UInt32
    public var width: Int
    public var height: Int
    public var pixelWidth: Int
    public var pixelHeight: Int
    public var refresh: Double
    public var x: Int
    public var y: Int
    public var mirrored: Bool

    public init(id: UInt32, width: Int, height: Int, pixelWidth: Int, pixelHeight: Int, refresh: Double, x: Int, y: Int, mirrored: Bool) {
        self.id = id; self.width = width; self.height = height; self.pixelWidth = pixelWidth; self.pixelHeight = pixelHeight
        self.refresh = refresh; self.x = x; self.y = y; self.mirrored = mirrored
    }

    /// What differs, in words; empty when nothing does.
    public func differences(to b: MainDisplay) -> [String] {
        var out: [String] = []
        if id != b.id { out.append("the main display changed (\(id) → \(b.id))") }
        if width != b.width || height != b.height { out.append("its size changed (\(width)×\(height) → \(b.width)×\(b.height))") }
        if pixelWidth != b.pixelWidth || pixelHeight != b.pixelHeight { out.append("its resolution changed") }
        if abs(refresh - b.refresh) > 0.5 { out.append("its refresh rate changed") }
        if x != b.x || y != b.y { out.append("its position changed") }
        if mirrored != b.mirrored { out.append("its mirroring changed") }
        return out
    }
}

/// Whether the window server is answering quickly: `rounds` round trips in a row under `Limits.healthyMs`.
public enum Health {
    public static func healthy(_ samplesMs: [Double], rounds: Int = 3) -> Bool {
        samplesMs.count >= rounds && samplesMs.suffix(rounds).allSatisfy { $0 < Limits.healthyMs }
    }
}

/// Crash recovery must never rely on a reusable process ID alone.
public enum WindowRecovery {
    /// Once the user switches to a third app the baseline is stale for the rest of the step.
    public struct FocusGuard {
        private var yielded = false
        public init() {}
        public mutating func shouldRestore(front: Int32, target: Int32, baseline: Int32) -> Bool {
            if front > 0 && front != target && front != baseline { yielded = true }
            return !yielded && front == target && target > 0 && baseline > 0 && baseline != target
        }
    }

    /// Wine games may be borderless without AXFullScreen, or windowed in a wrapper. The installed Sikarugir wrapper
    /// runs plain `wine` with no preloader (bug note 2026-12-13T21-59-57), as the Rust game guards already know.
    public static func gameProcess(name: String, executablePath: String? = nil) -> Bool {
        func isGame(_ value: String) -> Bool {
            let path = value.trimmingCharacters(in: .whitespacesAndNewlines)
                .lowercased()
                .replacingOccurrences(of: "\\", with: "/")
            let exe = path.split(separator: "/").last.map(String.init) ?? ""
            if exe.hasSuffix(".log") { return false }
            if path.contains("/steamapps/common/") { return true }
            if ["democracy4.exe", "democracy 4.exe", "democracy 4", "democracy4",
                "sikarugir", "wine", "wine64", "wine64-preloader", "wine-preloader"].contains(exe) {
                return true
            }
            return ["sikarugir", "democracy 4", "democracy4", "wine64", "wine-preloader"]
                .contains { path.contains($0) }
        }
        return isGame(name) || (executablePath.map(isGame) ?? false)
    }

    /// A target can be behind another window when the move begins.
    public static func mayChangeFullScreen(target: Int32, expectedFront: Int32, front: Int32,
                                            active: Bool, protected: Bool) -> Bool {
        target > 0 && front > 0 && front != target && expectedFront == front && !active && !protected
    }

    public static func protectedFront(name: String, frames: [CGRect], main: CGRect,
                                      executablePath: String? = nil) -> Bool {
        return gameProcess(name: name, executablePath: executablePath)
            || (!main.isEmpty && frames.contains { $0.contains(main) })
    }

    /// A frame write cannot return a normal window to an inactive Space.
    public static func safeDestination(fullScreen: Bool, spaces: [UInt64], mainSpace: UInt64, protected: Bool) -> Bool {
        !protected && (fullScreen || (mainSpace != 0 && spaces == [mainSpace]))
    }

    public static func canInspect(_ window: Snapshot, mainSpace: UInt64, minimized: Bool?) -> Bool {
        !window.fullScreen && minimized == false && mainSpace != 0 && window.spaces == [mainSpace]
    }

    public struct Snapshot: Equatable {
        public let id: UInt32
        public let frame: CGRect
        public let spaces: [UInt64]
        public let fullScreen: Bool

        public init(id: UInt32, frame: CGRect, spaces: [UInt64], fullScreen: Bool) {
            self.id = id
            self.frame = frame
            self.spaces = spaces.sorted()
            self.fullScreen = fullScreen
        }

        public func matches(_ current: Snapshot, sameElement: Bool) -> Bool {
            sameElement && id != 0 && !frame.isEmpty && self == current
        }
    }

    /// A temporary foreground change is not evidence that the moved window was lost.
    public static func deferReturn(force: Bool, ownerAlive: Bool, sameWindow: Bool, onWorkScreen: Bool) -> Bool {
        !force && ownerAlive && sameWindow && onWorkScreen
    }

    /// Force limits the wait. It never grants ownership of a window.
    public static func canRestore(target: Int32, front: Int32, active: Bool, hidden: Bool,
                                  sameWindow: Bool, onWorkScreen: Bool, rollingBackOpen: Bool,
                                  fullScreen: Bool, typingPaused: Bool) -> Bool {
        background(target: target, front: front, active: active, hidden: hidden)
            && sameWindow && onWorkScreen && (!fullScreen || typingPaused) && (!rollingBackOpen || typingPaused)
    }

    public static func sameOwner(saved: Double?, current: Double?, name: String, running: String?) -> Bool {
        guard let saved, let current, saved.isFinite, saved > 0 else { return false }
        return saved == current && !name.isEmpty && name == running
    }

    public static func background(target: Int32, front: Int32, active: Bool, hidden: Bool) -> Bool {
        target > 0 && front > 0 && target != front && !active && !hidden
    }
}

/// Compare the controls before numbering, clipping or merging them for display.
/// Element identity catches replacements with identical labels and geometry.
public struct InputState<Element: Equatable>: Equatable {
    public let frame: CGRect
    public let title: String
    public let targets: [Target]
    public let elements: [Element]
    public let focus: Focus?
    public let focusedElement: Element?
    private let verified: Bool

    public init(frame: CGRect, title: String, targets: [Target], elements: [Element],
                focus: Focus?, focusedElement: Element?, verified: Bool) {
        self.frame = frame
        self.title = title
        self.targets = targets
        self.elements = elements
        self.focus = focus
        self.focusedElement = focusedElement
        self.verified = verified
    }

    public func permitsInput(with fresh: Self) -> Bool {
        verified && fresh.verified && self == fresh
    }
}

/// A failed look retires the picture but leaves the original admission's rollback valid.
public struct Observation {
    public private(set) var id: UUID?
    public private(set) var rollback: UUID?

    public init() {}

    public mutating func begin(_ verb: Verb, expected: UUID?) -> Bool {
        switch verb {
        case .click, .scroll, .type, .key:
            guard let id, expected == id else { return false }
        case .status, .rollbackInspection: return true
        default: break
        }
        id = nil
        return true
    }

    public mutating func publish(freshInspection: UUID?) -> UUID {
        let next = UUID()
        id = next
        rollback = freshInspection
        return next
    }
}
