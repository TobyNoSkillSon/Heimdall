// One controlled window on the work screen, and the verbs Heimdall drives it with. Every verb answers a JSON object
// (`Reply.json`): the agent's text plus what Heimdall's gates check (the window title, the focused control, the
// numbered targets in picture pixels) and what the sentinel saw of the user's side during the step.
import AppKit
import CPrivate
import VScreenCore

public struct Reply {
    public var ok = true
    public var text = ""
    public var app: String?
    public var bundle: String?
    public var look: Look?
    public var focus: Focus?
    public var picture: String?
    public var mapping: Mapping?
    public var owner: Sentinel.Report?
    /// `done` is waiting for the user to pause typing before the window goes back.
    public var pending = false

    public static func error(_ s: String) -> Reply { Reply(ok: false, text: s) }

    public var json: [String: Any] {
        var d: [String: Any] = ["ok": ok, "text": text, "pending": pending]
        if let app { d["app"] = app }
        if let bundle { d["bundle"] = bundle }
        if let picture { d["picture"] = picture }
        if let l = look {
            d["title"] = l.title
            let scale = mapping?.scale ?? 1
            d["targets"] = l.targets.map { t -> [String: Any] in
                var e: [String: Any] = ["id": t.id, "kind": t.kind, "label": t.label,
                                        "x": Int(t.frame.minX * scale), "y": Int(t.frame.minY * scale),
                                        "w": Int(t.frame.width * scale), "h": Int(t.frame.height * scale)]
                if let v = t.value { e["value"] = v }
                return e
            }
        }
        if let m = mapping { d["size"] = [Int(m.imageSize.width), Int(m.imageSize.height)] }
        if let f = focus {
            var e: [String: Any] = ["kind": f.kind, "label": f.label]
            if let v = f.value { e["value"] = v }
            d["focus"] = e
        }
        if let r = owner {
            d["owner"] = ["clean": r.clean, "line": r.line, "samples": r.samples, "front_away_ms": r.frontAwayMs,
                         "on_top_ms": r.targetOnTopMs, "space_changed": r.spaceChanged,
                         "events": r.events.map { "\($0.ms) ms \($0.what)" }]
        }
        return d
    }
}

public final class Session {
    private var screen: WorkScreen?
    private var win: AppWindow?
    private var original: (frame: CGRect, spaces: [UInt64], fullScreen: Bool)?
    private var last: Look?
    private var mapping: Mapping?
    private var shot = 0
    private let outDir: String
    /// Which session this is (Heimdall uses the app's name): its pictures and its state file carry it.
    public let key: String
    static let logLock = NSLock()
    static var logs: [String: FileHandle] = [:]
    public private(set) var lastUse = Date()
    public let started = Date()
    public var isOpen: Bool { win != nil }
    /// `done` waits for the user to pause typing this long before a full-screen app goes back (re-entering full screen
    /// makes macOS bring the app forward for a moment).
    public static let typingPause: Double = 1.5
    /// How long `done` itself waits for that pause before answering and finishing later.
    public static let doneWait: Double = 15
    public private(set) var pending = false
    /// Who gets one of the five screens; a sixth open waits its turn.
    public static let admission = Admission(capacity: Limits.maxScreens)
    /// The user's main display as the session found it; any difference after a step aborts everything.
    static var baselineMain: MainDisplay?
    static let abortLock = NSLock()
    public private(set) static var aborted: String?

    public init(outDir: String, key: String = "main") {
        self.outDir = outDir
        self.key = key.lowercased().map { $0.isLetter || $0.isNumber ? $0 : "-" }.reduce("") { $0 + String($1) }
        for d in ["/pictures", "/state"] { try? FileManager.default.createDirectory(atPath: outDir + d, withIntermediateDirectories: true) }
    }

    static func abort(_ why: String) {
        abortLock.lock(); if aborted == nil { aborted = "{user}'s main display changed: \(why)" }; abortLock.unlock()
    }

    /// One line in runs.jsonl, from any session (one writer at a time).
    static func writeLog(_ outDir: String, _ entry: [String: Any]) {
        guard let d = try? JSONSerialization.data(withJSONObject: entry) else { return }
        logLock.lock(); defer { logLock.unlock() }
        let path = outDir + "/runs.jsonl"
        if logs[path] == nil {
            if !FileManager.default.fileExists(atPath: path) { FileManager.default.createFile(atPath: path, contents: nil) }
            logs[path] = FileHandle(forWritingAtPath: path)
            logs[path]?.seekToEndOfFile()
        }
        logs[path]?.write(d); logs[path]?.write("\n".data(using: .utf8)!)
    }

    private var statePath: String { outDir + "/state/\(key).json" }

    /// What a crash needs to put the window back, written when it moves to the work screen.
    private func saveState(_ w: AppWindow, _ o: (frame: CGRect, spaces: [UInt64], fullScreen: Bool)) {
        let d: [String: Any] = ["helper": getpid(), "pid": w.pid, "wid": w.wid, "app": w.appName, "x": o.frame.minX, "y": o.frame.minY,
                                "w": o.frame.width, "h": o.frame.height, "spaces": o.spaces, "fullscreen": o.fullScreen]
        if let data = try? JSONSerialization.data(withJSONObject: d) { try? data.write(to: URL(fileURLWithPath: statePath), options: .atomic) }
    }

    public func handle(_ args: [String]) -> Reply {
        lastUse = Date()
        let t0 = Date()
        let before = OwnerState.now(ignoring: nil, workScreen: screen?.bounds)
        Session.abortLock.lock()
        if Session.baselineMain == nil { Session.baselineMain = Displays.main() }
        let base = Session.baselineMain!
        Session.abortLock.unlock()
        var reply: Reply
        let pre = base.differences(to: Displays.main())
        if !pre.isEmpty {
            reply = .error("ABORTED before acting: {user}'s main display is not as the session found it (\(pre.joined(separator: "; ")))")
            Session.abort(pre.joined(separator: "; "))
        } else {
            switch Verb.parse(args) {
            case .failure(let msg): reply = .error(msg.message)
            case .success(let verb):
                do { reply = try run(verb) } catch { reply = .error("\(error)") }
            }
            let post = base.differences(to: Displays.main())
            if !post.isEmpty {
                reply.ok = false
                reply.text += "\nABORTED: {user}'s main display changed during this step (\(post.joined(separator: "; "))); every window goes back"
                Session.abort(post.joined(separator: "; "))
            }
        }
        let after = OwnerState.now(ignoring: nil, workScreen: screen?.bounds)
        // The log keeps the shape of a call and what the user's side did, never typed text or window contents.
        var shown = args
        if args.first?.lowercased() == "type" { shown = ["type", "<\(args.dropFirst().joined(separator: " ").count) characters>"] }
        var entry: [String: Any] = ["t": ISO8601DateFormatter().string(from: Date()), "session": key, "args": shown,
                                    "ms": Int(Date().timeIntervalSince(t0) * 1000), "ok": reply.ok, "pending": reply.pending,
                                    "front_before": before.frontName, "front_after": after.frontName,
                                    "space_before": before.mainSpace, "space_after": after.mainSpace]
        if let r = reply.owner {
            entry["owner_clean"] = r.clean; entry["front_away_ms"] = r.frontAwayMs; entry["on_top_ms"] = r.targetOnTopMs
            entry["samples"] = r.samples; entry["events"] = r.events.map { "\($0.ms) ms \($0.what)" }
        }
        Session.writeLog(outDir, entry)
        return reply
    }

    private func run(_ verb: Verb) throws -> Reply {
        switch verb {
        case .status:
            guard let w = win else { return Reply(text: "nothing open") }
            return Reply(text: "\(w.appName) on the work screen" + (pending ? ", going back when {user} pauses typing" : ""), app: w.appName)
        case .open(let app, let window): return try open(app, window: window)
        case .done: return finish(force: false)
        default: break
        }
        guard let w = win, !pending else { return .error("nothing open; open the app first") }
        let s = Sentinel(target: w.pid, front: OwnerState.liveFront().0, space: OwnerState.now(ignoring: nil, workScreen: nil).mainSpace,
                         workScreen: screen?.bounds)
        var stopped = false
        defer { if !stopped { _ = s.stop() } }   // a step that throws must not leave the sentinel running
        var reply: Reply
        switch verb {
        case .see:
            reply = try see()
        case .click(let target, let point, let count, let right):
            let (global, what) = try resolve(target: target, point: point)
            Input.click(pid: w.pid, window: w.wid, frame: w.frame, at: global, count: count, right: right)
            reply = try after("clicked \(what)")
        case .type(let text):
            Input.type(pid: w.pid, window: w.wid, text: text)
            reply = try after("typed \(text.count) characters")
        case .key(let spec):
            Input.key(pid: w.pid, window: w.wid, combo: Keys.parse(spec)!)
            reply = try after("pressed \(spec)")
        case .scroll(let target, let point, let dir, let amount):
            let (global, what) = target == nil && point == nil
                ? (CGPoint(x: w.frame.midX, y: w.frame.midY), "the middle")
                : try resolve(target: target, point: point)
            Input.scroll(pid: w.pid, window: w.wid, frame: w.frame, at: global, lines: Int32(dir == "up" ? amount : -amount))
            reply = try after("scrolled \(dir) at \(what)")
        default: reply = Reply()
        }
        let r = s.stop(); stopped = true
        reply.owner = r
        reply.text += "\n" + r.line
        reply.app = w.appName
        return reply
    }

    // MARK: open / done

    private func open(_ name: String, window title: String?) throws -> Reply {
        if let w = win {
            if w.appName.lowercased() == name.lowercased() {
                pending = false   // a put-back still waiting for a typing pause is called off: the agent is back
                var r = try see(); r.text = "already open\n" + r.text; r.app = w.appName; return r
            }
            _ = finish(force: true)
        }
        guard !Apps.isRefused(name) else { return .error("refused: \(name) is never driven") }
        let before = OwnerState.now(ignoring: nil, workScreen: nil)
        let app = try Apps.launch(name)
        let pid = app.processIdentifier
        let appName = app.localizedName ?? name
        guard !Apps.isRefused(appName) else { return .error("refused: \(appName) is never driven") }
        // Keys go to the app's key window: if the user is in this app right now, they could land in his window.
        if before.frontPid == pid { return .error("refused: \(appName) is the app {user} is using right now; try again when they have moved on") }
        AX.wake(pid: pid)
        let (wid, frame) = try Apps.mainWindow(pid: pid, titled: title)
        guard let ax = Apps.axWindow(pid: pid, wid: wid) else { throw VError("cannot reach \(appName)'s window through Accessibility") }
        var w = AppWindow(pid: pid, wid: wid, ax: ax, appName: appName)
        original = (frame, Spaces.of(window: wid), w.fullScreen)

        // One of five screens; a sixth open waits here, in order, until one is free.
        guard Session.admission.acquire(key, timeout: Limits.admissionWait) else {
            return .error("waited \(Int(Limits.admissionWait / 60)) minutes for one of the \(Limits.maxScreens) work screens; all are still in use")
        }
        if screen == nil {
            do { screen = try WorkScreen() } catch { Session.admission.release(key); throw error }
        }
        let s = screen!
        let sentinel = Sentinel(target: pid, front: before.frontPid, space: before.mainSpace, workScreen: s.bounds)
        let onWork = { s.bounds.contains(CGPoint(x: w.frame.midX, y: w.frame.midY)) }
        if w.fullScreen {
            // Leaving full screen drops the window on the desktop Space of its display for a moment. Poll every
            // 10 ms and move it the instant it is a normal window, so it spends as little time there as possible.
            // The app is hidden first, so its window cannot draw on his desktop on the way (measured: 114 ms on top
            // of his screen without, 0 with). Hiding hides all its windows, so only when he has none of them on screen.
            let hide = ProcessInfo.processInfo.environment["WS_HIDE"] != "0" && Apps.onScreenWindows(pid: pid, besides: wid) == 0
            if hide { _ = app.hide(); waitUntil(1, every: 0.01) { app.isHidden } }
            AX.set(ax, "AXFullScreen", kCFBooleanFalse)
            waitUntil(6, every: 0.01) { !w.fullScreen }
            for _ in 0..<300 {
                AX.setFrame(ax, s.usable)
                if onWork() { break }
                usleep(10_000)
            }
            if hide { _ = app.unhide(); waitUntil(1, every: 0.01) { !app.isHidden } }
        } else {
            AX.setFrame(ax, s.usable)
            waitUntil(3, every: 0.02) { onWork() }
        }
        // the window can come back with a new number after leaving full screen
        if !onWork() || w.frame == .zero {
            if let (nid, _) = try? Apps.mainWindow(pid: pid, titled: title, wait: 1), let nax = Apps.axWindow(pid: pid, wid: nid) {
                w = AppWindow(pid: pid, wid: nid, ax: nax, appName: appName)
                AX.setFrame(nax, s.usable)
                waitUntil(3, every: 0.02) { s.bounds.contains(CGPoint(x: w.frame.midX, y: w.frame.midY)) }
            }
        }
        guard s.bounds.contains(CGPoint(x: w.frame.midX, y: w.frame.midY)) else {
            win = w; _ = sentinel.stop(); _ = finish(force: true)
            throw VError("\(appName)'s window would not move to the work screen")
        }
        // leaving full screen animates for a while and can undo a resize made during it: re-fit until it sticks
        for _ in 0..<8 {
            let f = w.frame
            if abs(f.width - s.usable.width) <= 2 && abs(f.height - s.usable.height) <= 2 && abs(f.minX - s.usable.minX) <= 2 { break }
            AX.setFrame(w.ax, s.usable)
            usleep(400_000)
        }
        win = w; pending = false; last = nil
        saveState(w, original!)
        // Chromium and AppKit spend the first click on an inactive window making it key. Spend it here, on the
        // empty middle of the title bar, so the agent's first click counts.
        Input.click(pid: pid, window: w.wid, frame: w.frame, at: CGPoint(x: w.frame.midX, y: w.frame.minY + 6), count: 1, right: false)
        usleep(500_000)   // first paint on the new display
        let report = sentinel.stop()
        var r: Reply
        do { r = try see() } catch {
            _ = finish(force: true)   // nothing half-open: the window goes back and its screen slot frees
            throw error
        }
        r.text = "\(appName) is on the work screen (was \(original!.fullScreen ? "full screen on its own Space" : "a window")); \(report.line)\n" + r.text
        r.owner = report
        r.app = appName
        r.bundle = app.bundleIdentifier ?? ""
        return r
    }

    /// Puts the window back where it was and removes the work screen. A full-screen app goes back only after the user
    /// has paused typing for `typingPause` s: macOS brings an app forward while it enters full screen, and keys he
    /// pressed in that moment would land in it. Without `force`, `done` waits up to `doneWait` s for the pause and
    /// otherwise answers `pending`; `retryPending` finishes it later.
    public func finish(force: Bool) -> Reply {
        guard let w = win, let o = original else { screen?.remove(); screen = nil; Session.admission.release(key); return Reply(text: "nothing open") }
        if o.fullScreen {
            let deadline = Date().addingTimeInterval(force ? 30 : Session.doneWait)
            while secondsSinceTyping() < Session.typingPause && Date() < deadline { usleep(50_000) }
            if secondsSinceTyping() < Session.typingPause && !force {
                pending = true
                return Reply(text: "\(w.appName) stays on the work screen until {user} pauses typing for \(Session.typingPause) s, then goes back to full screen; nothing else to do", app: w.appName, pending: true)
            }
        }
        let before = OwnerState.now(ignoring: nil, workScreen: nil)
        let sentinel = Sentinel(target: w.pid, front: before.frontPid, space: before.mainSpace, workScreen: screen?.bounds)
        var how = ""
        if o.fullScreen {
            // Full screen again while still on the work screen; macOS carries that Space home when the work screen
            // goes away. The sentinel gives the front back to the user's app in the tick the app takes it.
            AX.set(w.ax, "AXFullScreen", kCFBooleanTrue)
            waitUntil(6, every: 0.02) { w.fullScreen }
            usleep(300_000)
            how = w.fullScreen ? "full screen again" : "could not make it full screen again"
        } else {
            // macOS cannot move another app's window to a Space it is not showing: a window that lived on a Space the user
            // is not looking at would land on the one he is. Hide the app on the way (when he has no other window of
            // it showing), so it reappears where he next opens it instead of popping up in front of him.
            let away = !o.spaces.contains(before.mainSpace) && Apps.onScreenWindows(pid: w.pid, besides: w.wid) == 0
            let app = NSRunningApplication(processIdentifier: w.pid)
            if away { _ = app?.hide() }
            AX.setFrame(w.ax, o.frame)
            waitUntil(3, every: 0.02) { !(self.screen?.bounds.contains(CGPoint(x: w.frame.midX, y: w.frame.midY)) ?? false) }
            how = Spaces.of(window: w.wid) == o.spaces ? "back on its Space at its old size"
                : away ? "back at its old size, hidden (its Space was not the one {user} is on; it shows when they open the app)"
                : "back at its old size, on a different Space"
        }
        screen?.remove(); screen = nil
        Session.admission.release(key)
        usleep(500_000)
        let report = sentinel.stop()
        let spaces = Spaces.of(window: w.wid)
        win = nil; original = nil; last = nil; pending = false
        try? FileManager.default.removeItem(atPath: statePath)
        let after = OwnerState.now(ignoring: nil, workScreen: nil)
        let same = before.frontPid == after.frontPid && before.mainSpace == after.mainSpace
        return Reply(text: "put back: \(w.appName) \(how) (Space \(spaces.map(String.init).joined(separator: ",")), was \(o.spaces.map(String.init).joined(separator: ","))); work screen removed; \(report.line); "
                     + (same ? "their front app (\(after.frontName)) and Space are the same as before" : "WARNING their front app or Space differs: \(before.frontName)/\(before.mainSpace) → \(after.frontName)/\(after.mainSpace)"),
                     app: w.appName, owner: report)
    }

    /// A `done` that was waiting for a typing pause: finish it if he has paused now. True when it is finished.
    public func retryPending() -> Reply? {
        guard pending else { return nil }
        guard secondsSinceTyping() >= Session.typingPause else { return nil }
        pending = false
        return finish(force: true)
    }

    /// Puts back every window a crashed helper left behind (its state files), first thing at start. macOS has
    /// already moved them off the dead work screen onto the user's main display; each is hidden at once (so it stops
    /// showing there), then, after a typing pause, returned to full screen or to its old frame.
    /// `owner`: only that helper's windows (the session's watcher); nil: only windows whose helper is gone (a new
    /// helper at start), never a live session's.
    public static func repair(outDir: String, owner: Int32? = nil) -> [String] {
        let dir = outDir + "/state"
        let files = (try? FileManager.default.contentsOfDirectory(atPath: dir))?.filter { $0.hasSuffix(".json") } ?? []
        var lines: [String] = []
        for f in files {
            let path = dir + "/" + f
            var mine = true
            defer { if mine { try? FileManager.default.removeItem(atPath: path) } }
            guard let data = FileManager.default.contents(atPath: path),
                  let d = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else { continue }
            // whose window is it: this owner's only (the watcher), or a dead helper's only (a new helper at start)
            let helper = (d["helper"] as? NSNumber)?.int32Value ?? 0
            if let owner, helper != owner { mine = false; continue }
            if owner == nil, helper > 0, helper != getpid(), kill(helper, 0) == 0 { mine = false; continue }
            guard let pid = (d["pid"] as? NSNumber)?.int32Value, let wid = (d["wid"] as? NSNumber)?.uint32Value,
                  let app = NSRunningApplication(processIdentifier: pid) else { continue }
            let name = d["app"] as? String ?? "?"
            let full = d["fullscreen"] as? Bool ?? false
            let frame = CGRect(x: d["x"] as? Double ?? 0, y: d["y"] as? Double ?? 0, width: d["w"] as? Double ?? 800, height: d["h"] as? Double ?? 600)
            let others = Apps.onScreenWindows(pid: pid, besides: wid)
            if others == 0 { _ = app.hide() }
            guard let ax = Apps.axWindow(pid: pid, wid: wid) else { lines.append("\(name): window gone"); if others == 0 { _ = app.unhide() }; continue }
            let w = AppWindow(pid: pid, wid: wid, ax: ax, appName: name)
            let deadline = Date().addingTimeInterval(30)
            while secondsSinceTyping() < typingPause && Date() < deadline { usleep(50_000) }
            let front = OwnerState.liveFront().0
            let sentinel = Sentinel(target: pid, front: front, space: OwnerState.now(ignoring: nil, workScreen: nil).mainSpace, workScreen: nil)
            if full {
                if others == 0 { _ = app.unhide() }
                AX.set(ax, "AXFullScreen", kCFBooleanTrue)
                let until = Date().addingTimeInterval(6)
                while !w.fullScreen && Date() < until { usleep(20_000) }
                usleep(300_000)
            } else {
                AX.setFrame(ax, frame)
                if others == 0 { _ = app.unhide() }
            }
            let r = sentinel.stop()
            lines.append("\(name): " + (full ? (w.fullScreen ? "full screen again" : "could not make it full screen again") : "back at its old frame") + "; \(r.line)")
        }
        return lines
    }

    // MARK: seeing and diffs

    private func see() throws -> Reply {
        guard let w = win else { throw VError("nothing open") }
        let frame = w.frame
        guard let img = Capture.window(w.wid) else { throw VError("could not capture the window") }
        var targets = AX.targets(window: w.ax, origin: frame.origin, size: frame.size)
        if let prev = last?.targets { targets = Targets.keepNumbers(previous: prev, next: targets) }
        let map = Mapping(windowSize: frame.size, maxWidth: 1280)
        shot += 1
        let path = outDir + "/pictures/\(key)-see-\(shot).jpg"
        try Capture.annotated(img, targets: targets, mapping: map, to: path)
        mapping = map
        let focus = AX.focusInfo(pid: w.pid)
        let look = Look(title: w.title, focus: focus?.phrase, targets: targets, imageHash: Capture.fingerprint(img))
        last = look
        var lines = ["picture: \(Int(map.imageSize.width))×\(Int(map.imageSize.height)); click x y uses its pixels",
                     "title: \(look.title)", "focus: \(look.focus ?? "none")"]
        lines += targets.map(\.line)
        return Reply(text: lines.joined(separator: "\n"), look: look, focus: focus, picture: path, mapping: map)
    }

    /// Waits for the picture to settle, looks again and says what changed (no picture: `see` gives one).
    private func after(_ did: String) throws -> Reply {
        guard let w = win else { throw VError("nothing open") }
        let old = last
        var prev = Capture.window(w.wid).map(Capture.fingerprint) ?? 0
        usleep(250_000)
        let deadline = Date().addingTimeInterval(1.5)
        while Date() < deadline {
            usleep(150_000)
            let cur = Capture.window(w.wid).map(Capture.fingerprint) ?? 0
            if cur == prev { break }
            prev = cur
        }
        var r = try see()
        if let p = r.picture { try? FileManager.default.removeItem(atPath: p) }
        r.picture = nil
        let changes = old.map { Changes.describe(before: $0, after: r.look!) } ?? ["(first look)"]
        r.text = ([did] + changes).joined(separator: "\n")
        return r
    }

    private func resolve(target: Int?, point: CGPoint?) throws -> (CGPoint, String) {
        guard let w = win else { throw VError("nothing open") }
        let f = w.frame
        if let n = target {
            guard let t = last?.targets.first(where: { $0.id == n }) else { throw VError("no target \(n); see first") }
            let c = t.center
            return (CGPoint(x: f.minX + c.x, y: f.minY + c.y), "\(t.id) \(t.kind) \"\(Labels.clip(t.label, 40))\"")
        }
        guard let p = point, let m = mapping, m.contains(imagePoint: p) else { throw VError("that point is outside the picture") }
        let wp = m.toWindow(p)
        return (CGPoint(x: f.minX + wp.x, y: f.minY + wp.y), "\(Int(p.x)),\(Int(p.y))")
    }

    private func waitUntil(_ seconds: Double, every: Double = 0.1, _ cond: () -> Bool) {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline { if cond() { return }; usleep(useconds_t(every * 1_000_000)) }
    }
}
