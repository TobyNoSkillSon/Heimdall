// heimdall-workscreen-displays: the display holder. The only process that makes or removes work screens (virtual
// displays), at most five, one change at a time with a window-server health check between (docs/workscreen.md). The
// work-screen helper starts it as its child and speaks one JSON line each way:
//   {"id":"d1","add":true}          → {"id":"d1","ok":true,"id_display":7,"x":…,"y":…,"w":1280,"h":800}
//   {"id":"d2","remove":7}          → {"id":"d2","ok":true}
//   {"id":"d3","list":true}         → {"id":"d3","ok":true,"displays":[7]}
// When its input closes (the helper exited or crashed) or on SIGTERM/SIGINT/SIGHUP, it removes its screens one at a
// time and exits. It writes <data>/holder.heartbeat every second for the session's watcher.
// `heimdall-workscreen-displays --ping` prints one window-server round trip and the main display, then exits: the
// watcher runs it as a child with a hard timeout, so the watcher itself never waits on the window server.
import AppKit
import VScreenCore
import VScreenMac

if CommandLine.arguments.dropFirst().first == "--ping" {
    let ms = Displays.pingMs()
    let m = Displays.main()
    let d: [String: Any] = ["ms": ms, "main": ["id": m.id, "w": m.width, "h": m.height, "pw": m.pixelWidth, "ph": m.pixelHeight,
                                                "hz": m.refresh, "x": m.x, "y": m.y, "mirrored": m.mirrored],
                            "displays": Displays.active().count]
    if let j = try? JSONSerialization.data(withJSONObject: d), let s = String(data: j, encoding: .utf8) { print(s) }
    exit(0)
}

let dataDir = CommandLine.arguments.dropFirst().first ?? NSTemporaryDirectory()
// Review 14 Nov: a reply written to a dead helper must never kill the holder (SIGPIPE would, taking every screen at
// once); its own process group, so a group kill aimed at the helper leaves it to remove its screens one by one.
signal(SIGPIPE, SIG_IGN)
setsid()
_ = NSApplication.shared
NSApp.setActivationPolicy(.prohibited)
let outLock = NSLock()
func send(_ d: [String: Any]) {
    guard var j = try? JSONSerialization.data(withJSONObject: d) else { return }
    j.append(0x0A)
    outLock.lock()
    _ = j.withUnsafeBytes { write(1, $0.baseAddress, $0.count) }   // errors ignored: the helper may be gone
    outLock.unlock()
}
func log(_ s: String) { FileHandle.standardError.write("\(ISO8601DateFormatter().string(from: Date())) \(s)\n".data(using: .utf8)!) }

let work = DispatchQueue(label: "holder.work")   // one request at a time
func teardown(_ why: String) -> Never {
    log("removing \(Displays.count) work screens one at a time (\(why))")
    work.sync { Displays.removeAll() }
    try? FileManager.default.removeItem(atPath: dataDir + "/holder.heartbeat")
    log("done")
    exit(0)
}
var sources: [DispatchSourceSignal] = []
for sig in [SIGTERM, SIGINT, SIGHUP] {
    signal(sig, SIG_IGN)
    let s = DispatchSource.makeSignalSource(signal: sig, queue: .global())
    s.setEventHandler { teardown("signal \(sig)") }
    s.resume()
    sources.append(s)
}
let beat = DispatchSource.makeTimerSource(queue: .global())
beat.schedule(deadline: .now(), repeating: 1)
beat.setEventHandler { try? "\(Date().timeIntervalSince1970) \(Displays.count) \(getpid()) \(getppid())".write(toFile: dataDir + "/holder.heartbeat", atomically: true, encoding: .utf8) }
beat.resume()

Thread.detachNewThread {
    while let line = readLine() {
        guard let d = (line.data(using: .utf8).flatMap { try? JSONSerialization.jsonObject(with: $0) }) as? [String: Any] else { continue }
        let rid = d["id"] as? String ?? ""
        work.async {
            var r: [String: Any] = ["id": rid]
            do {
                if d["add"] != nil {
                    let (id, b) = try Displays.add()
                    r["ok"] = true; r["id_display"] = id
                    r["x"] = b.minX; r["y"] = b.minY; r["w"] = b.width; r["h"] = b.height
                    log("added work screen \(id) (\(Displays.count) now)")
                } else if let id = (d["remove"] as? NSNumber)?.uint32Value {
                    try Displays.remove(id)
                    r["ok"] = true
                    log("removed work screen \(id) (\(Displays.count) now)")
                } else if d["list"] != nil {
                    r["ok"] = true; r["count"] = Displays.count
                } else {
                    r["ok"] = false; r["text"] = "unknown request"
                }
            } catch {
                r["ok"] = false; r["text"] = "\(error)"
                log("refused: \(error)")
            }
            send(r)
        }
    }
    teardown("input closed")
}
RunLoop.main.run()
