// heimdall-workscreen: the work screens for Heimdall's `computer` tool (docs/workscreen.md). Heimdall starts it on
// demand as its own child and speaks JSON lines over stdin/stdout.
//
// Input requires the observation UUID from the last successful look:
// {"id":"r7","session":"discord","observation":"<UUID>","args":["click","12"]}.
// A bare array selects "main" and carries no observation.
// A reply:   {"id":"r7","session":"discord", ...Reply.json}.
// Each session holds one app's window on its own work screen (a virtual display) and has its own serial queue, so
// sessions run at the same time and one session's requests run in order. A request waits its turn; {"cancel":"r7"}
// drops it if it has not started. {"status":true} lists the sessions and their queues.
//
// At start it first puts back any window a crashed helper left (state files). It puts every window back and exits
// when Heimdall closes stdin (Heimdall quit or crashed), when its last session is done, after 15 idle minutes, after
// 2 hours, or on SIGTERM/SIGINT/SIGHUP.
// Usage: heimdall-workscreen <data folder>   (pictures, state and runs.jsonl go there)
import AppKit
import ApplicationServices
import VScreenCore
import VScreenMac

let outDir = CommandLine.arguments.dropFirst().first ?? (NSTemporaryDirectory() + "heimdall-workscreen")
let idleLimit: TimeInterval = 15 * 60, hardLimit: TimeInterval = 2 * 3600
try? FileManager.default.createDirectory(atPath: outDir + "/state", withIntermediateDirectories: true)
signal(SIGPIPE, SIG_IGN)   // a reply to a Heimdall that is gone must not kill this process mid put-back
func writeHeartbeat() {
    try? "\(Date().timeIntervalSince1970) 0 \(getpid())".write(toFile: outDir + "/helper.heartbeat", atomically: true, encoding: .utf8)
}
let repairOnly = CommandLine.arguments.contains("--repair")
if !repairOnly {
    // First thing: a fresh heartbeat (an old one must not make the watcher stop this new helper), then the data
    // folder to itself for its whole life: one helper at a time, so one holder, one set of state files.
    writeHeartbeat()
    let lockFD = open(outDir + "/helper.lock", O_CREAT | O_RDWR, 0o600)
    var waited = 0.0
    while lockFD >= 0 && flock(lockFD, LOCK_EX | LOCK_NB) != 0 {
        if waited > 300 { FileHandle.standardError.write("another work-screen helper still holds \(outDir)\n".data(using: .utf8)!); exit(3) }
        usleep(500_000); waited += 0.5; writeHeartbeat()
    }
}

_ = NSApplication.shared
NSApp.setActivationPolicy(.prohibited)   // no Dock icon, never active
AXUIElementSetMessagingTimeout(AXUIElementCreateSystemWide(), 1.0)   // a hung app answers in 1 s or not at all
let started = Date()

/// Puts back windows a dead helper left, under a lock: the session's watcher and a new helper never repair at once.
func repairLocked(owner: Int32? = nil) -> [String] {
    let fd = open(outDir + "/repair.lock", O_CREAT | O_RDWR, 0o600)
    if fd >= 0 { flock(fd, LOCK_EX) }
    defer { if fd >= 0 { flock(fd, LOCK_UN); close(fd) } }
    return Session.repair(outDir: outDir, owner: owner)
}
if repairOnly {
    let args = CommandLine.arguments
    let owner = args.firstIndex(of: "--owner").flatMap { args.count > $0 + 1 ? Int32(args[$0 + 1]) : nil }
    let lines = repairLocked(owner: owner)
    print(lines.isEmpty ? "nothing to put back" : lines.joined(separator: " | "))
    exit(0)
}
// The display holder sits beside this binary; this helper only asks it for screens.
Holder.executable = ((Bundle.main.executablePath ?? CommandLine.arguments[0]) as NSString).deletingLastPathComponent + "/heimdall-workscreen-displays"
Holder.dataDir = outDir
// Heartbeat for the session's watcher, from the main run loop: stale when this process stops running it.
let beat = Timer(timeInterval: 1, repeats: true) { _ in writeHeartbeat() }
RunLoop.main.add(beat, forMode: .common)
let outLock = NSLock()

func send(_ reply: [String: Any]) {
    guard var d = try? JSONSerialization.data(withJSONObject: reply) else { return }
    d.append(0x0A)
    outLock.lock(); FileHandle.standardOutput.write(d); outLock.unlock()
}

/// The sessions and their queues.
final class Hub {
    private let lock = NSLock()
    private var sessions: [String: (session: Session, queue: DispatchQueue)] = [:]
    private var waiting: [String: String] = [:]   // request id → session, while queued
    private var cancelled = Set<String>()
    var aborting = false
    private(set) var lastUse = Date()

    func entry(_ key: String) -> (session: Session, queue: DispatchQueue) {
        lock.lock(); defer { lock.unlock() }
        if let e = sessions[key] { return e }
        let e = (Session(outDir: outDir, key: key), DispatchQueue(label: "workscreen.\(key)"))
        sessions[key] = e
        return e
    }

    func submit(id: String, key: String, args: [String], observation: UUID? = nil) {
        guard !Session.admission.stopping else { return }
        lastUse = Date()
        let e = entry(key)
        lock.lock(); waiting[id] = key; lock.unlock()
        e.queue.async { [self] in
            lock.lock()
            waiting[id] = nil
            let dropped = cancelled.remove(id) != nil
            lock.unlock()
            var reply: [String: Any]
            if Session.admission.stopping { return }
            if dropped {
                reply = ["ok": false, "text": "cancelled before it ran", "cancelled": true]
            } else if let why = Session.aborted {
                reply = ["ok": false, "text": "ABORTED: \(why); every window is being put back and nothing more runs in this session"]
            } else {
                reply = e.session.handle(args, observation: observation).json
            }
            if Session.aborted != nil && !self.aborting {
                self.aborting = true
                // Everything back, one at a time, then this helper exits; the next call starts a fresh one.
                DispatchQueue.global().async { shutdown(Session.aborted ?? "aborted") }
            }
            reply["id"] = id; reply["session"] = key
            send(reply)
            lastUse = Date()
        }
    }

    /// Drops a request that has not started; one already running finishes.
    func cancel(_ id: String) -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard waiting[id] != nil else { return false }
        cancelled.insert(id)
        return true
    }

    var status: [String: Any] {
        lock.lock(); defer { lock.unlock() }
        let open = sessions.filter { $0.value.session.isOpen }.map { $0.key }.sorted()
        return ["sessions": open, "queued": waiting.count]
    }

    /// True when no session holds a window (nothing to put back, nothing queued).
    var idle: Bool {
        lock.lock(); defer { lock.unlock() }
        return waiting.isEmpty && !sessions.values.contains { $0.session.isOpen }
    }

    /// Puts every window back, each on its own queue (after what is already queued), within `seconds`.
    func finishAll(seconds: Double) -> [String] {
        lock.lock(); let all = sessions; lock.unlock()
        let group = DispatchGroup()
        var lines: [String] = []
        let linesLock = NSLock()
        let deadline = DispatchTime.now() + seconds
        for (key, e) in all {
            // one after another: each waits for the previous screen's removal to settle
            group.enter()
            e.queue.async {
                defer { group.leave() }
                // An in-flight admission may only have acquired its window after EOF.
                guard e.session.isOpen else { return }
                let t = e.session.finish(force: true).text
                linesLock.lock(); lines.append("\(key): \(t)"); linesLock.unlock()
            }
            if group.wait(timeout: deadline) == .timedOut { break }
        }
        return lines
    }

    /// Sessions whose `done` waits for a typing pause: finish them when he pauses.
    func retryPending() {
        lock.lock(); let all = sessions; lock.unlock()
        for (_, e) in all {
            e.queue.async {
                guard !Session.admission.stopping else { return }
                _ = e.session.retryPending()
            }
        }
    }
}

let hub = Hub()

let shutdownOnce = NSLock()
var shuttingDown = false
func shutdown(_ why: String) -> Never {
    shutdownOnce.lock()
    if shuttingDown { shutdownOnce.unlock(); while true { sleep(60) } }   // the first caller exits the process
    Session.admission.shutdown()
    shuttingDown = true
    shutdownOnce.unlock()
    // Windows back one session at a time (each screen removed by the holder after the window server settles), at
    // most 150 s; then the holder gets its input closed and removes anything left, one at a time, on its own. Never a
    // bulk removal: this process exiting no longer takes any display with it.
    let lines = hub.finishAll(seconds: 150)
    Holder.shared.close(waiting: 120)
    try? FileManager.default.removeItem(atPath: outDir + "/helper.heartbeat")
    FileHandle.standardError.write("heimdall-workscreen stopping (\(why)): \(lines.joined(separator: " | "))\n".data(using: .utf8)!)
    exit(0)
}

// A crash left windows behind: put them back before anything else.
let repaired = repairLocked()
if !repaired.isEmpty { FileHandle.standardError.write("repaired: \(repaired.joined(separator: " | "))\n".data(using: .utf8)!) }

var sources: [DispatchSourceSignal] = []
for sig in [SIGTERM, SIGINT, SIGHUP] {
    signal(sig, SIG_IGN)
    let src = DispatchSource.makeSignalSource(signal: sig, queue: .global())
    src.setEventHandler { shutdown("signal \(sig)") }
    src.resume()
    sources.append(src)
}
let timer = DispatchSource.makeTimerSource(queue: .global())
timer.schedule(deadline: .now() + 1, repeating: 1)
timer.setEventHandler {
    hub.retryPending()
    if Date().timeIntervalSince(hub.lastUse) > idleLimit { shutdown("idle 15 min") }
    if Date().timeIntervalSince(started) > hardLimit { shutdown("2 h limit") }
}
timer.resume()

Thread.detachNewThread {
    var n = 0
    while let line = readLine(strippingNewline: true) {
        n += 1
        let obj = line.data(using: .utf8).flatMap { try? JSONSerialization.jsonObject(with: $0) }
        if let args = obj as? [String] { hub.submit(id: "r\(n)", key: "main", args: args); continue }
        guard let d = obj as? [String: Any] else { send(["ok": false, "text": "a request is one JSON object or array"]); continue }
        if let id = d["cancel"] as? String { send(["id": id, "ok": hub.cancel(id), "text": "cancel"]); continue }
        if d["status"] != nil { var s = hub.status; s["ok"] = true; s["id"] = d["id"] as? String ?? "status"; send(s); continue }
        guard let args = d["args"] as? [String] else { send(["ok": false, "id": d["id"] as? String ?? "", "text": "args missing"]); continue }
        hub.submit(id: d["id"] as? String ?? "r\(n)", key: d["session"] as? String ?? "main", args: args,
                   observation: (d["observation"] as? String).flatMap { UUID(uuidString: $0) })
    }
    shutdown("stdin closed")
}
RunLoop.main.run()
