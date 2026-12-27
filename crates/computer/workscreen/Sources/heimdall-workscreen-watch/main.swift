// heimdall-workscreen-watch: the work-screen session's watcher (dead-man's switch). Heimdall starts it beside the
// helper; it lives only while that session does (Toby, 14 Nov 11:02: no standing guardian; nothing at login, nothing
// in the background, no phone messages). Foundation only: it never talks to the window server itself, so it cannot
// hang on it; its one window-server check is a child (`heimdall-workscreen-displays --ping`) killed after 2 s.
//
// Every second: is the helper alive with a fresh heartbeat (under 10 s), is its display holder alive, does the window
// server answer in 2 s, is Toby's main display as it was. On a trip: SIGTERM the helper (it puts windows back and
// lets the holder remove the screens one at a time), SIGKILL it after 30 s; wait for the holder to finish however long
// it takes (it is never killed: that would remove its screens at once); then put back whatever windows of this
// session are left from the state files (`heimdall-workscreen <data> --repair --owner <helper pid>`, retried while the
// window server is slow). Only this session's holder (its parent was this helper) and state files count. A pause of
// the watcher itself (the Mac slept) skips that tick's checks. Exits when helper and holder are gone and no window is
// left out, or after 2 h 15 min. Every step is a line in <data>/watch.log.
// Usage: heimdall-workscreen-watch <data> <helper pid> <helper binary> <holder binary>
import Foundation

let args = CommandLine.arguments
guard args.count >= 5, let helperPid = Int32(args[2]) else { print("usage: heimdall-workscreen-watch <data> <helper pid> <helper> <holder>"); exit(2) }
let data = args[1], helperBin = args[3], holderBin = args[4]
let started = Date()
let logFile = FileHandle(forWritingAtPath: data + "/watch.log") ?? {
    FileManager.default.createFile(atPath: data + "/watch.log", contents: nil)
    return FileHandle(forWritingAtPath: data + "/watch.log")!
}()
logFile.seekToEndOfFile()
func log(_ s: String) { logFile.write("\(ISO8601DateFormatter().string(from: Date())) \(s)\n".data(using: .utf8)!) }

func alive(_ pid: Int32) -> Bool { pid > 0 && kill(pid, 0) == 0 }
func heartbeat(_ name: String) -> (age: Double, pid: Int32)? {
    guard let s = try? String(contentsOfFile: data + "/\(name).heartbeat", encoding: .utf8) else { return nil }
    let parts = s.split(separator: " ")
    guard let t = parts.first.flatMap({ Double($0) }) else { return nil }
    return (Date().timeIntervalSince1970 - t, parts.count > 2 ? Int32(parts[2]) ?? 0 : 0)
}
/// This session's windows still out: state files written by this helper.
func stateLeft() -> Bool {
    let dir = data + "/state"
    return ((try? FileManager.default.contentsOfDirectory(atPath: dir)) ?? []).contains { f in
        guard f.hasSuffix(".json"), let d = FileManager.default.contents(atPath: dir + "/" + f),
              let j = try? JSONSerialization.jsonObject(with: d) as? [String: Any] else { return false }
        return (j["helper"] as? NSNumber)?.int32Value == helperPid
    }
}
/// This session's display holder: the one whose parent was this helper when first seen.
var holderPid: Int32 = 0
func ownHolder() -> Int32 {
    if holderPid == 0, let s = try? String(contentsOfFile: data + "/holder.heartbeat", encoding: .utf8) {
        let parts = s.split(separator: " ")
        if parts.count > 3, Int32(parts[3]) == helperPid, let p = Int32(parts[2]) { holderPid = p; log("display holder \(p)") }
    }
    return holderPid
}

/// Runs a program with a hard timeout; its output, or nil when it ran out of time (it is killed).
func run(_ path: String, _ argv: [String], timeout: Double) -> String? {
    let p = Process()
    p.executableURL = URL(fileURLWithPath: path)
    p.arguments = argv
    let out = Pipe(); p.standardOutput = out; p.standardError = FileHandle.nullDevice
    guard (try? p.run()) != nil else { return nil }
    let deadline = Date().addingTimeInterval(timeout)
    while p.isRunning && Date() < deadline { usleep(20_000) }
    if p.isRunning { p.terminate(); usleep(200_000); if p.isRunning { kill(p.processIdentifier, SIGKILL) }; return nil }
    return String(data: out.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8)
}
/// The window server's answer and Toby's main display, or nil when it did not answer in 2 s.
func ping() -> [String: Any]? {
    guard let s = run(holderBin, ["--ping"], timeout: 2), let d = s.data(using: .utf8),
          let j = try? JSONSerialization.jsonObject(with: d) as? [String: Any] else { return nil }
    return j
}
func mainKey(_ j: [String: Any]?) -> String {
    guard let m = j?["main"] as? [String: Any] else { return "?" }
    return ["id", "w", "h", "pw", "ph", "x", "y", "mirrored"].map { "\(m[$0] ?? "")" }.joined(separator: ",")
}

var baseline = ping()
for _ in 0..<30 where baseline == nil { sleep(1); baseline = ping() }
guard baseline != nil else { log("the window server did not answer for 30 s at start"); exit(1) }
let baseMain = mainKey(baseline)
log("watching helper \(helperPid); main display \(baseMain)")

func trip(_ why: String) -> Never {
    log("TRIP: \(why)")
    if alive(helperPid) {
        kill(helperPid, SIGTERM)
        let deadline = Date().addingTimeInterval(30)
        while alive(helperPid) && Date() < deadline { usleep(200_000) }
        if alive(helperPid) { log("helper still running after 30 s: SIGKILL"); kill(helperPid, SIGKILL) }
    }
    // The holder sees its input close and removes the screens one at a time, slow on purpose and slower while the
    // window server is: wait for it however long it takes. It is never killed: that would remove its screens at once.
    let h = ownHolder()
    var waited = 0
    while alive(h) { sleep(1); waited += 1; if waited % 30 == 0 { log("the display holder is still removing screens (\(waited) s)") } }
    for attempt in 1...6 where stateLeft() {
        if ping() == nil { log("window server slow; repair waits (\(attempt))"); sleep(10); continue }
        let r = run(helperBin, [data, "--repair", "--owner", String(helperPid)], timeout: 120)
        log("repair \(attempt): \(r?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "timed out")")
    }
    log(stateLeft() ? "windows still out after repair attempts" : "all windows back")
    exit(1)
}

var slowPings = 0
var lastTick = Date()
while true {
    sleep(1)
    // The watcher itself was paused (the Mac slept): heartbeats and pings look old for a reason that is not a stall.
    let gap = Date().timeIntervalSince(lastTick); lastTick = Date()
    if gap > 5 { log("paused \(Int(gap)) s (sleep?); checks skipped this tick"); slowPings = 0; continue }
    let h = ownHolder()
    let holderUp = alive(h)
    if !alive(helperPid) {
        if holderUp || stateLeft() { trip("the helper exited with work screens or windows still out") }
        log("session over"); exit(0)
    }
    if let hb = heartbeat("helper"), hb.pid == helperPid, hb.age > 10 { trip("the helper stopped answering (heartbeat \(Int(hb.age)) s old)") }
    if h != 0 && !holderUp && stateLeft() { trip("the display holder died with windows out") }
    let p = ping()
    if p == nil { slowPings += 1; log("window server did not answer in 2 s (\(slowPings))") } else { slowPings = 0 }
    if slowPings >= 2 { trip("the window server stalled (no answer in 2 s, twice)") }
    if p != nil && mainKey(p) != baseMain { trip("{user}'s main display changed (\(baseMain) → \(mainKey(p)))") }
    if Date().timeIntervalSince(started) > 2 * 3600 + 900 { trip("the session's 2 h 15 min limit") }
}
