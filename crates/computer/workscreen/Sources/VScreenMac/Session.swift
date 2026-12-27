// One controlled window on the work screen, and the verbs Heimdall drives it with. Every verb answers a JSON object
// (`Reply.json`): the agent's text plus what Heimdall's gates check (the window title, the focused control, the
// numbered targets in picture pixels) and what the sentinel saw of Toby's side during the step.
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
    public var toby: Sentinel.Report?
    /// Restoration is waiting for a typing pause, safe foreground or original Space.
    public var pending = false
    public var inspection: UUID?
    public var observation: UUID?

    public static func error(_ s: String) -> Reply { Reply(ok: false, text: s) }

    public var json: [String: Any] {
        var d: [String: Any] = ["ok": ok, "text": text, "pending": pending]
        if let observation { d["observation"] = observation.uuidString }
        if let inspection { d["inspection"] = inspection.uuidString }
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
        if let r = toby {
            d["toby"] = ["clean": r.clean, "line": r.line, "samples": r.samples, "front_away_ms": r.frontAwayMs,
                         "on_top_ms": r.targetOnTopMs, "space_changed": r.spaceChanged,
                         "events": r.events.map { "\($0.ms) ms \($0.what)" }]
        }
        return d
    }
}

public final class Session {
    private var screen: WorkScreen?
    private var win: AppWindow?
    private var owner: NSRunningApplication?
    private var original: (frame: CGRect, spaces: [UInt64], fullScreen: Bool)?
    private var last: Look?
    private var captured: InputState<AX.Element>?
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
    /// `done` waits for Toby to pause typing this long before a full-screen app goes back (re-entering full screen
    /// makes macOS bring the app forward for a moment).
    public static let typingPause: Double = 1.5
    /// How long `done` itself waits for that pause before answering and finishing later.
    public static let doneWait: Double = 15
    public private(set) var pending = false
    /// Who gets one of the five screens; a sixth open waits its turn.
    public static let admission = Admission(capacity: Limits.maxScreens)
    /// Toby's main display as the session found it; any difference after a step aborts everything.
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
        var d: [String: Any] = ["helper": getpid(), "pid": w.pid, "wid": w.wid, "app": w.appName, "x": o.frame.minX, "y": o.frame.minY,
                                "w": o.frame.width, "h": o.frame.height, "spaces": o.spaces, "fullscreen": o.fullScreen]
        if let launched = NSRunningApplication(processIdentifier: w.pid)?.launchDate {
            d["launched"] = launched.timeIntervalSince1970
        }
        if let data = try? JSONSerialization.data(withJSONObject: d) { try? data.write(to: URL(fileURLWithPath: statePath), options: .atomic) }
    }

    public func handle(_ args: [String], observation expected: UUID? = nil) -> Reply {
        guard !Session.admission.stopping else { return .error("shutting down") }
        lastUse = Date()
        let t0 = Date()
        let before = DesktopState.now(ignoring: nil, workScreen: screen?.bounds)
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
                if !observation.begin(verb, expected: expected) {
                    reply = .error("stale or missing observation; see first")
                } else {
                    do { reply = try run(verb) } catch { reply = .error("\(error)") }
                }
            }
            let post = base.differences(to: Displays.main())
            if !post.isEmpty {
                reply.ok = false
                reply.text += "\nABORTED: {user}'s main display changed during this step (\(post.joined(separator: "; "))); every window goes back"
                Session.abort(post.joined(separator: "; "))
            }
        }
        if reply.ok, reply.look != nil {
            reply.observation = observation.publish(freshInspection: reply.inspection)
        } else if observation.id == nil {
            last = nil
            captured = nil
            mapping = nil
        }
        let after = DesktopState.now(ignoring: nil, workScreen: screen?.bounds)
        // The log keeps the shape of a call and what Toby's side did, never typed text or window contents.
        var shown = args
        if args.first?.lowercased() == "type" { shown = ["type", "<\(args.dropFirst().joined(separator: " ").count) characters>"] }
        var entry: [String: Any] = ["t": ISO8601DateFormatter().string(from: Date()), "session": key, "args": shown,
                                    "ms": Int(Date().timeIntervalSince(t0) * 1000), "ok": reply.ok, "pending": reply.pending,
                                    "front_before": before.frontName, "front_after": after.frontName,
                                    "space_before": before.mainSpace, "space_after": after.mainSpace]
        if let r = reply.toby {
            entry["toby_clean"] = r.clean; entry["front_away_ms"] = r.frontAwayMs; entry["on_top_ms"] = r.targetOnTopMs
            entry["samples"] = r.samples; entry["events"] = r.events.map { "\($0.ms) ms \($0.what)" }
        }
        Session.writeLog(outDir, entry)
        return reply
    }

    private var observation = Observation()

    private func run(_ verb: Verb) throws -> Reply {
        guard !Session.admission.stopping else { return .error("shutting down") }
        if case .rollbackInspection(let token) = verb {
            guard observation.rollback == token else { return .error("inspection no longer owns this session") }
            observation = Observation()
            return finish(force: false)
        }
        switch verb {
        case .status:
            guard let w = win else { return Reply(text: "nothing open") }
            return Reply(text: "\(w.appName) on the work screen" + (pending ? ", going back when {user} pauses typing" : ""), app: w.appName)
        case .inspect(let pid, let app): return try open(app, window: nil, inspectPID: pid)
        case .open(let app, let window): return try open(app, window: window)
        case .done: return finish(force: false)
        default: break
        }
        guard let w = win, !pending else { return .error("nothing open; open the app first") }
        let front = DesktopState.liveFront().0
        guard front > 0, front != w.pid, !DesktopState.protectedFront(front) else { return .error("refused: foreground ownership changed") }
        let s = Sentinel(target: w.pid, front: front, space: DesktopState.now(ignoring: nil, workScreen: nil).mainSpace,
                         workScreen: screen?.bounds)
        var stopped = false
        defer { if !stopped { _ = s.stop() } }   // a step that throws must not leave the sentinel running
        let frame = w.frame
        // The UUID orders requests, but the app can change independently between them.
        switch verb {
        case .click, .scroll, .type, .key:
            var liveID: UInt32 = 0
            guard let captured, let app = owner, !frame.isEmpty,
                  captured.permitsInput(with: AX.inputState(w, frame: frame)),
                  _AXUIElementGetWindow(w.ax, &liveID) == .success, liveID == w.wid,
                  !app.isTerminated, NSRunningApplication(processIdentifier: w.pid) == app,
                  !app.isActive, !app.isHidden, w.frame == captured.frame,
                  screen?.bounds.contains(captured.frame) == true,
                  DesktopState.liveFront().0 == front, !Session.admission.stopping else {
                return .error("window, controls or focus changed; see again")
            }
        default: break
        }
        var reply: Reply
        switch verb {
        case .see:
            reply = try see()
        case .click(let target, let point, let count, let right):
            let (global, what) = try resolve(target: target, point: point, frame: frame)
            Input.click(pid: w.pid, window: w.wid, frame: frame, at: global, count: count, right: right)
            reply = try after("clicked \(what)")
        case .type(let text):
            Input.type(pid: w.pid, window: w.wid, text: text)
            reply = try after("typed \(text.count) characters")
        case .key(let spec):
            Input.key(pid: w.pid, window: w.wid, combo: Keys.parse(spec)!)
            reply = try after("pressed \(spec)")
        case .scroll(let target, let point, let dir, let amount):
            let (global, what) = target == nil && point == nil
                ? (CGPoint(x: frame.midX, y: frame.midY), "the middle")
                : try resolve(target: target, point: point, frame: frame)
            Input.scroll(pid: w.pid, window: w.wid, frame: frame, at: global, lines: Int32(dir == "up" ? amount : -amount))
            reply = try after("scrolled \(dir) at \(what)")
        default: reply = Reply()
        }
        let r = s.stop(); stopped = true
        reply.toby = r
        reply.text += "\n" + r.line
        reply.app = w.appName
        return reply
    }

    // MARK: open / done

    private func open(_ name: String, window title: String?, inspectPID: pid_t? = nil) throws -> Reply {
        let before = DesktopState.now(ignoring: nil, workScreen: nil)
        guard !DesktopState.protectedFront(before.frontPid) else { return .error("refused: foreground protected or changed") }
        // An interrupted move has no published look. Finish restoring it before allowing reuse.
        if pending && last == nil { return .error("waiting to restore the previous window") }
        if let pid = inspectPID, let w = win {
            var id: UInt32 = 0
            guard !pending, w.pid == pid, w.appName == name, let app = owner, !app.isTerminated,
                  NSRunningApplication(processIdentifier: pid) == app,
                  WindowRecovery.background(target: pid, front: DesktopState.liveFront().0, active: app.isActive, hidden: app.isHidden),
                  _AXUIElementGetWindow(w.ax, &id) == .success, id == w.wid,
                  screen?.bounds.contains(w.frame) == true else { return .error("refused: inspection owner changed") }
            var r = try see()
            r.app = name
            r.bundle = app.bundleIdentifier ?? ""
            return r
        }
        if let w = win {
            if w.appName.lowercased() == name.lowercased() {
                pending = false   // a put-back still waiting for a typing pause is called off: the agent is back
                var r = try see(); r.text = "already open\n" + r.text; r.app = w.appName; return r
            }
            _ = finish(force: true)
        }
        guard !Apps.isRefused(name), !WindowRecovery.gameProcess(name: name) else { return .error("refused: \(name) is never driven") }
        let app: NSRunningApplication
        if let expected = inspectPID {
            guard let running = NSRunningApplication(processIdentifier: expected), running.localizedName == name,
                  !running.isTerminated, !running.isHidden, !running.isActive else {
                return .error("refused: inspection target changed")
            }
            app = running
        } else {
            guard !Session.admission.stopping else { return .error("shutting down") }
            app = try Apps.launch(name)
        }
        let pid = app.processIdentifier
        let appName = app.localizedName ?? name
        guard !Apps.isRefused(appName), !WindowRecovery.gameProcess(name: appName, executablePath: app.executableURL?.path) else { return .error("refused: \(appName) is never driven") }
        // Keys go to the app's key window: if Toby is in this app right now, they could land in his window.
        if before.frontPid == pid { return .error("refused: \(appName) is the app {user} is using right now; try again when they have moved on") }
        guard !Session.admission.stopping else { return .error("shutting down") }
        AX.wake(pid: pid)
        let (wid, frame) = try Apps.mainWindow(pid: pid, titled: title)
        guard let ax = Apps.axWindow(pid: pid, wid: wid) else { throw VError("cannot reach \(appName)'s window through Accessibility") }
        var w = AppWindow(pid: pid, wid: wid, ax: ax, appName: appName)
        let requested = WindowRecovery.Snapshot(id: wid, frame: frame, spaces: Spaces.of(window: wid), fullScreen: w.fullScreen)

        guard WindowRecovery.safeDestination(fullScreen: requested.fullScreen, spaces: requested.spaces,
                                             mainSpace: before.mainSpace, protected: false) else {
            return .error("refused: a normal window must be on the current Space")
        }
        if inspectPID != nil && !WindowRecovery.canInspect(requested, mainSpace: before.mainSpace, minimized: AX.bool(ax, "AXMinimized")) {
            return .error("refused: inspection needs a normal background window on the current Space")
        }

        // One of five screens; a sixth open waits here, in order, until one is free.
        guard Session.admission.acquire(key, timeout: Limits.admissionWait) else {
            return .error("waited \(Int(Limits.admissionWait / 60)) minutes for one of the \(Limits.maxScreens) work screens; all are still in use")
        }
        // Admission can wait minutes. The original focus check is stale by now.
        let current = DesktopState.liveFront().0
        guard current == before.frontPid, current != pid, !app.isTerminated,
              !DesktopState.protectedFront(current), !Session.admission.stopping else {
            Session.admission.release(key)
            return .error("refused: target or foreground changed while waiting")
        }
        if screen == nil {
            do { screen = try WorkScreen() } catch { Session.admission.release(key); throw error }
        }
        let s = screen!
        let atMove = DesktopState.now(ignoring: nil, workScreen: s.bounds)
        guard atMove.frontPid == current,
              WindowRecovery.safeDestination(fullScreen: requested.fullScreen, spaces: requested.spaces,
                                             mainSpace: atMove.mainSpace, protected: DesktopState.protectedFront(current)),
              inspectPID == nil || WindowRecovery.canInspect(requested, mainSpace: atMove.mainSpace, minimized: AX.bool(ax, "AXMinimized")),
              let (selected, selectedFrame) = try? Apps.mainWindow(pid: pid, titled: title, wait: 0),
              selected == wid, selectedFrame == requested.frame,
              let liveAX = Apps.axWindow(pid: pid, wid: selected),
              requested.matches(.init(id: selected, frame: w.frame, spaces: Spaces.of(window: selected),
                                      fullScreen: w.fullScreen), sameElement: CFEqual(ax, liveAX)),
              !app.isTerminated, NSRunningApplication(processIdentifier: pid) == app,
              WindowRecovery.background(target: pid, front: atMove.frontPid, active: app.isActive, hidden: app.isHidden),
              DesktopState.liveFront().0 == atMove.frontPid, !Session.admission.stopping else {
            s.remove()
            screen = nil
            Session.admission.release(key)
            return .error("refused: window or foreground changed while waiting")
        }
        owner = app
        original = (requested.frame, requested.spaces, requested.fullScreen)
        let sentinel = Sentinel(target: pid, front: atMove.frontPid, space: atMove.mainSpace, workScreen: s.bounds)
        let onWork = { s.bounds.contains(CGPoint(x: w.frame.midX, y: w.frame.midY)) }
        if requested.fullScreen {
            // Leaving full screen drops the window on the desktop Space of its display for a moment. Poll every
            // 10 ms and move it the instant it is a normal window, so it spends as little time there as possible.
            // The app is hidden first, so its window cannot draw on his desktop on the way (measured: 114 ms on top
            // of his screen without, 0 with). Hiding hides all its windows, so only when he has none of them on screen.
            func canTransition() -> Bool {
                !Session.admission.stopping && !app.isTerminated &&
                    WindowRecovery.mayChangeFullScreen(target: pid, expectedFront: atMove.frontPid,
                        front: DesktopState.liveFront().0, active: app.isActive, protected: DesktopState.protectedFront(atMove.frontPid))
            }
            let hide = ProcessInfo.processInfo.environment["WS_HIDE"] != "0" && !app.isHidden
                && Apps.onScreenWindows(pid: pid, besides: wid) == 0 && canTransition() && app.hide()
            if hide { waitUntil(1, every: 0.01) { app.isHidden } }
            guard canTransition() else {
                if hide { _ = app.unhide() }
                _ = sentinel.stop()
                s.remove()
                screen = nil
                owner = nil
                original = nil
                Session.admission.release(key)
                return .error("refused: foreground changed before full-screen exit")
            }
            AX.set(ax, "AXFullScreen", kCFBooleanFalse)
            waitUntil(6, every: 0.01) { !w.fullScreen }
            let transitionFrame = w.frame
            for _ in 0..<300 {
                guard !Session.admission.stopping, !app.isTerminated, !app.isActive, DesktopState.liveFront().0 == atMove.frontPid,
                      !w.fullScreen, !transitionFrame.isEmpty, w.frame == transitionFrame else { break }
                AX.setFrame(ax, s.usable)
                if onWork() { break }
                usleep(10_000)
            }
            if hide { _ = app.unhide(); waitUntil(1, every: 0.01) { !app.isHidden } }
        } else {
            AX.setFrame(ax, s.usable)
            waitUntil(3, every: 0.02) { onWork() }
        }
        // Full-screen exit can renumber the same AX window. Never substitute another main window.
        var liveID: UInt32 = 0
        if requested.fullScreen, onWork(), _AXUIElementGetWindow(ax, &liveID) == .success, liveID != 0 {
            w.wid = liveID
        }
        guard !w.frame.isEmpty, onWork(), _AXUIElementGetWindow(ax, &liveID) == .success, liveID == w.wid else {
            win = w; _ = sentinel.stop(); _ = finish(force: true, rollingBackOpen: true)
            throw VError("\(appName)'s window would not move to the work screen")
        }
        // From here the window is ours to restore, even if the foreground changes mid-resize.
        win = w
        saveState(w, original!)
        // leaving full screen animates for a while and can undo a resize made during it: re-fit until it sticks
        for _ in 0..<8 {
            guard !Session.admission.stopping, onWork(), !app.isTerminated, !app.isActive, DesktopState.liveFront().0 == atMove.frontPid,
                  _AXUIElementGetWindow(ax, &liveID) == .success, liveID == w.wid else {
                _ = sentinel.stop()
                pending = true
                throw VError("window changed during admission")
            }
            let f = w.frame
            if abs(f.width - s.usable.width) <= 2 && abs(f.height - s.usable.height) <= 2 && abs(f.minX - s.usable.minX) <= 2 { break }
            guard DesktopState.liveFront().0 == atMove.frontPid else {
                _ = sentinel.stop()
                pending = true
                throw VError("foreground changed before resize")
            }
            AX.setFrame(w.ax, s.usable)
            usleep(400_000)
        }
        // The last resize can finish asynchronously. Recheck before any input.
        guard !Session.admission.stopping, onWork(), !app.isTerminated, !app.isHidden, !app.isActive,
              DesktopState.liveFront().0 == atMove.frontPid,
              _AXUIElementGetWindow(ax, &liveID) == .success, liveID == w.wid else {
            _ = sentinel.stop()
            pending = true
            throw VError("window changed before input")
        }
        pending = false; last = nil; captured = nil
        // Chromium and AppKit spend the first click on an inactive window making it key. Spend it here, on the
        // empty middle of the title bar, so the agent's first click counts.
        // An automatic search must never send input, even to a presumed title bar.
        if inspectPID == nil {
            let frame = w.frame
            guard !Session.admission.stopping, DesktopState.liveFront().0 == atMove.frontPid else {
                _ = sentinel.stop()
                pending = true
                throw VError("foreground changed before input")
            }
            Input.click(pid: pid, window: w.wid, frame: frame, at: CGPoint(x: frame.midX, y: frame.minY + 6), count: 1, right: false)
        }
        usleep(500_000)   // first paint on the new display
        let report = sentinel.stop()
        if inspectPID != nil {
            guard report.clean, !app.isTerminated, !app.isActive, !app.isHidden,
                  DesktopState.liveFront().0 == atMove.frontPid, s.bounds.contains(w.frame),
                  _AXUIElementGetWindow(ax, &liveID) == .success, liveID == w.wid else {
                pending = true
                return .error("refused: inspection lost the window or foreground")
            }
        }
        var r: Reply
        do { r = try see() } catch {
            pending = true
            throw error
        }
        r.text = "\(appName) is on the work screen (was \(original!.fullScreen ? "full screen on its own Space" : "a window")); \(report.line)\n" + r.text
        if inspectPID != nil {
            r.inspection = UUID()
        }
        r.toby = report
        r.app = appName
        r.bundle = app.bundleIdentifier ?? ""
        return r
    }

    /// Puts the window back where it was and removes the work screen. A full-screen app goes back only after Toby
    /// has paused typing for `typingPause` s: macOS brings an app forward while it enters full screen, and keys he
    /// pressed in that moment would land in it. Without `force`, `done` waits up to `doneWait` s for the pause and
    /// otherwise answers `pending`; `retryPending` finishes it later.
    public func finish(force: Bool) -> Reply {
        finish(force: force, rollingBackOpen: false)
    }

    private func clearSession() {
        observation = Observation()
        try? FileManager.default.removeItem(atPath: statePath)
        screen?.remove(); screen = nil
        win = nil; owner = nil; original = nil; last = nil; captured = nil; mapping = nil; pending = false
        Session.admission.release(key)
    }

    // AX lookups may stall. Re-sample the desktop after them and just before a write.
    private static func safeReturn(_ before: DesktopState, fullScreen: Bool, spaces: [UInt64]) -> Bool {
        let protected = DesktopState.protectedFront(before.frontPid)
        let main = Spaces.uuid(of: CGMainDisplayID()) ?? ""
        let current = Spaces.current()[main] ?? 0
        return current == before.mainSpace && DesktopState.liveFront().0 == before.frontPid
            && WindowRecovery.safeDestination(fullScreen: fullScreen, spaces: spaces, mainSpace: current, protected: protected)
    }

    private func finish(force: Bool, rollingBackOpen: Bool) -> Reply {
        guard let w = win, let o = original else { screen?.remove(); screen = nil; Session.admission.release(key); return Reply(text: "nothing open") }
        let initialFrame = w.frame
        func deferReturn() -> Reply {
            pending = true
            return Reply(text: "Waiting for a safe foreground and the original Space before putting the window back.",
                         app: w.appName, pending: true)
        }
        if o.fullScreen {
            guard let app = owner, !app.isTerminated,
                  WindowRecovery.background(target: w.pid, front: DesktopState.liveFront().0, active: app.isActive, hidden: app.isHidden) else {
                if !force, let app = owner, !app.isTerminated { return deferReturn() }
                clearSession()
                return .error("restoration refused: window changed or in use; work screen removed")
            }
            let deadline = Date().addingTimeInterval(force ? 30 : Session.doneWait)
            while secondsSinceTyping() < Session.typingPause && Date() < deadline { usleep(50_000) }
            if secondsSinceTyping() < Session.typingPause && !force {
                pending = true
                return Reply(text: "\(w.appName) stays on the work screen until {user} pauses typing for \(Session.typingPause) s, then goes back to full screen; nothing else to do", app: w.appName, pending: true)
            }
        }
        let before = DesktopState.now(ignoring: nil, workScreen: nil)
        var liveID: UInt32 = 0
        let sameElement = _AXUIElementGetWindow(w.ax, &liveID) == .success && liveID == w.wid
        let frame = w.frame
        let onWork = screen?.bounds.contains(CGPoint(x: frame.midX, y: frame.midY)) == true
        guard let app = owner, !app.isTerminated, NSRunningApplication(processIdentifier: w.pid) == app,
              WindowRecovery.canRestore(target: w.pid, front: before.frontPid, active: app.isActive, hidden: app.isHidden,
                                        sameWindow: sameElement && !frame.isEmpty && frame == initialFrame,
                                        onWorkScreen: onWork, rollingBackOpen: rollingBackOpen,
                                        fullScreen: o.fullScreen, typingPaused: secondsSinceTyping() >= Session.typingPause),
              DesktopState.liveFront().0 == before.frontPid else {
            if WindowRecovery.deferReturn(force: force, ownerAlive: owner?.isTerminated == false,
                                          sameWindow: sameElement, onWorkScreen: onWork) { return deferReturn() }
            clearSession()
            return .error("restoration refused: window changed or in use; work screen removed")
        }
        guard Session.safeReturn(before, fullScreen: o.fullScreen, spaces: o.spaces) else {
            if !force { return deferReturn() }
            clearSession()
            return .error("unsafe restoration destination; work screen removed without moving the window explicitly")
        }
        let sentinel = Sentinel(target: w.pid, front: before.frontPid, space: before.mainSpace, workScreen: screen?.bounds)
        var how = ""
        if o.fullScreen {
            // Full screen again while still on the work screen; macOS carries that Space home when the work screen
            // goes away. The sentinel gives the front back to Toby's app in the tick the app takes it.
            AX.set(w.ax, "AXFullScreen", kCFBooleanTrue)
            waitUntil(6, every: 0.02) { w.fullScreen }
            usleep(300_000)
            how = w.fullScreen ? "full screen again" : "could not make it full screen again"
        } else {
            // Hide affects every window in the process, including off-Space
            // siblings. Restore only the window we actually borrowed.
            AX.setFrame(w.ax, o.frame, restoring: true)
            waitUntil(3, every: 0.02) { !(self.screen?.bounds.contains(CGPoint(x: w.frame.midX, y: w.frame.midY)) ?? false) }
            how = Spaces.of(window: w.wid) == o.spaces ? "back on its Space at its old size"
                : "back at its old size, on a different Space"
        }
        clearSession()
        usleep(500_000)
        let report = sentinel.stop()
        let spaces = Spaces.of(window: w.wid)
        let after = DesktopState.now(ignoring: nil, workScreen: nil)
        let same = before.frontPid == after.frontPid && before.mainSpace == after.mainSpace
        return Reply(text: "put back: \(w.appName) \(how) (Space \(spaces.map(String.init).joined(separator: ",")), was \(o.spaces.map(String.init).joined(separator: ","))); work screen removed; \(report.line); "
                     + (same ? "their front app (\(after.frontName)) and Space are the same as before" : "WARNING their front app or Space differs: \(before.frontName)/\(before.mainSpace) → \(after.frontName)/\(after.mainSpace)"),
                     app: w.appName, toby: report)
    }

    /// Recheck a deferred return after a typing pause. A protected destination stays pending.
    public func retryPending() -> Reply? {
        guard pending else { return nil }
        guard secondsSinceTyping() >= Session.typingPause else { return nil }
        pending = false
        return finish(force: false)
    }

    /// Puts back every window a crashed helper left behind (its state files), first thing at start. macOS has
    /// already moved them off the dead work screen onto Toby's main display; only a verified background window
    /// can be restored after a typing pause. Repair never hides or unhides the app.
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
            // A stale PID may now belong to a game or another application. Never
            // hide a whole process before checking the saved window and owner.
            guard WindowRecovery.sameOwner(saved: d["launched"] as? Double, current: app.launchDate?.timeIntervalSince1970,
                                           name: name, running: app.localizedName), !Apps.isRefused(name),
                  let ax = Apps.axWindow(pid: pid, wid: wid) else {
                lines.append("\(name): original window or owner unverified, left untouched")
                continue
            }
            let w = AppWindow(pid: pid, wid: wid, ax: ax, appName: name)
            let initialFrame = w.frame
            let deadline = Date().addingTimeInterval(30)
            while secondsSinceTyping() < typingPause && Date() < deadline { usleep(50_000) }
            let before = DesktopState.now(ignoring: nil, workScreen: nil)
            let front = before.frontPid
            let savedSpaces = (d["spaces"] as? [NSNumber] ?? []).map { $0.uint64Value }
            guard WindowRecovery.background(target: pid, front: front, active: app.isActive, hidden: app.isHidden),
                  !app.isTerminated, initialFrame != .zero, w.frame == initialFrame,
                  secondsSinceTyping() >= typingPause, Apps.axWindow(pid: pid, wid: wid) != nil,
                  full || Spaces.of(window: wid) == savedSpaces,
                  Session.safeReturn(before, fullScreen: full, spaces: savedSpaces) else {
                // Retire this crash record. A later startup must not move a
                // window that the user may have repositioned in the meantime.
                lines.append("\(name): repair skipped while in use")
                continue
            }
            let sentinel = Sentinel(target: pid, front: front, space: before.mainSpace, workScreen: nil)
            if full {
                AX.set(ax, "AXFullScreen", kCFBooleanTrue)
                let until = Date().addingTimeInterval(6)
                while !w.fullScreen && Date() < until { usleep(20_000) }
                usleep(300_000)
            } else {
                AX.setFrame(ax, frame, restoring: true)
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
        guard !Session.admission.stopping, let img = Capture.window(w.wid) else { throw VError("could not capture the window") }
        let state = AX.inputState(w, frame: frame)
        var targets = Targets.build(state.targets, window: frame.size)
        if let prev = last?.targets { targets = Targets.keepNumbers(previous: prev, next: targets) }
        let map = Mapping(windowSize: frame.size, maxWidth: 1280)
        shot += 1
        let path = outDir + "/pictures/\(key)-see-\(shot).jpg"
        guard !Session.admission.stopping else { throw VError("shutting down") }
        try Capture.annotated(img, targets: targets, mapping: map, to: path)
        mapping = map
        captured = state
        let focus = state.focus
        let look = Look(title: state.title, focus: focus?.phrase, targets: targets, imageHash: Capture.fingerprint(img))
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
        guard !Session.admission.stopping else { throw VError("shutting down") }
        var prev = Capture.window(w.wid).map(Capture.fingerprint) ?? 0
        usleep(250_000)
        let deadline = Date().addingTimeInterval(1.5)
        while Date() < deadline {
            usleep(150_000)
            guard !Session.admission.stopping else { throw VError("shutting down") }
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

    private func resolve(target: Int?, point: CGPoint?, frame f: CGRect) throws -> (CGPoint, String) {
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
