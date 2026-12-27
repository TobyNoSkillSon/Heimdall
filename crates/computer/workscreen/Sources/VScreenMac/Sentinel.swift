// The sentinel: while the helper acts, it watches what Toby has every 10 ms (the front app as the window server
// holds it, the Space his main display shows, the topmost window on his displays) and records every change with
// its time. When the controlled app takes the front (AppKit activates an app that enters full screen), it gives the
// front straight back to Toby's app in the same tick, and says how long the app held it.
import AppKit
import CPrivate
import VScreenCore

public final class Sentinel {
    public struct Event {
        public var ms: Int
        public var what: String
    }
    public struct Report {
        public var samples = 0
        public var events: [Event] = []
        /// Milliseconds the front was not Toby's app.
        public var frontAwayMs = 0
        /// Milliseconds a window of the controlled app was the topmost window on one of Toby's own displays.
        public var targetOnTopMs = 0
        public var spaceChanged = false
        public var gaveBack = 0
        public var clean: Bool { frontAwayMs == 0 && targetOnTopMs == 0 && !spaceChanged }

        /// One line for the agent and the log.
        public var line: String {
            if clean { return "{user}'s side unchanged (\(samples) checks, 10 ms apart)" }
            var parts: [String] = []
            if frontAwayMs > 0 { parts.append("their front app was away for \(frontAwayMs) ms" + (gaveBack > 0 ? " (given back)" : "")) }
            if targetOnTopMs > 0 { parts.append("the app's window showed on their screen for \(targetOnTopMs) ms") }
            if spaceChanged { parts.append("their Space changed") }
            return "{user}'s side: " + parts.joined(separator: "; ") + " (\(samples) checks)"
        }
    }

    private let target: pid_t
    private let baselineFront: pid_t
    private let baselineSpace: UInt64
    private let workScreen: CGRect?
    private var report = Report()
    private var running = true
    private let done = DispatchSemaphore(value: 0)
    private let lock = NSLock()
    private let started = Date()

    /// Starts watching. `front`/`space` are Toby's before the step began.
    public init(target: pid_t, front: pid_t, space: UInt64, workScreen: CGRect?) {
        self.target = target; baselineFront = front; baselineSpace = space; self.workScreen = workScreen
        Thread.detachNewThread { [self] in loop() }
    }

    private func loop() {
        let mainUUID = Spaces.uuid(of: CGMainDisplayID()) ?? ""
        var lastFront = baselineFront, lastSpace = baselineSpace, lastTopTarget = false
        var focus = WindowRecovery.FocusGuard()
        var awaySince: Date?, topSince: Date?
        while true {
            lock.lock(); let go = running; lock.unlock()
            let now = Date()
            let front = vsc_front_pid()
            if front != 0 && front != lastFront {
                note("front \(name(lastFront)) → \(name(front))")
                lastFront = front
            }
            // Give the front back the moment the controlled app took it from Toby.
            if focus.shouldRestore(front: front, target: target, baseline: baselineFront) {
                if awaySince == nil { awaySince = now }
                if go, let previous = NSRunningApplication(processIdentifier: baselineFront),
                   vsc_front_pid() == target, previous.activate(options: []) {
                    lock.lock(); report.gaveBack += 1; lock.unlock()
                }
            } else if front != 0 && front != baselineFront {
                if awaySince == nil { awaySince = now }
            } else if let s = awaySince {
                add(\.frontAwayMs, ms(since: s)); awaySince = nil
            }
            let space = Spaces.current()[mainUUID] ?? 0
            if space != 0 && space != lastSpace {
                note("Space \(lastSpace) → \(space)")
                lastSpace = space
                if space != baselineSpace { lock.lock(); report.spaceChanged = true; lock.unlock() }
            }
            let top = topIsTarget()
            if top != lastTopTarget {
                note(top ? "the app's window on top of their screen" : "the app's window left their screen")
                lastTopTarget = top
            }
            if top { if topSince == nil { topSince = now } } else if let s = topSince { add(\.targetOnTopMs, ms(since: s)); topSince = nil }
            lock.lock(); report.samples += 1; lock.unlock()
            if !go { break }
            usleep(10_000)
        }
        if let s = awaySince { add(\.frontAwayMs, ms(since: s)) }
        if let s = topSince { add(\.targetOnTopMs, ms(since: s)) }
        done.signal()
    }

    /// Stops after one last sample and returns what it saw.
    public func stop() -> Report {
        lock.lock(); running = false; lock.unlock()
        _ = done.wait(timeout: .now() + 2)
        lock.lock(); defer { lock.unlock() }
        return report
    }

    /// The topmost normal window on Toby's own displays belongs to the controlled app.
    private func topIsTarget() -> Bool {
        let info = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
        for w in info where (w[kCGWindowLayer as String] as? Int) == 0 {
            guard let b = w[kCGWindowBounds as String] as? [String: Any], let r = CGRect(dictionaryRepresentation: b as CFDictionary),
                  r.width > 1, r.height > 1 else { continue }
            if let ws = workScreen, ws.contains(CGPoint(x: r.midX, y: r.midY)) { continue }
            return (w[kCGWindowOwnerPID as String] as? pid_t) == target
        }
        return false
    }

    private func name(_ pid: pid_t) -> String { NSRunningApplication(processIdentifier: pid)?.localizedName ?? "pid \(pid)" }
    private func ms(since d: Date) -> Int { max(1, Int(Date().timeIntervalSince(d) * 1000)) }
    private func note(_ what: String) {
        lock.lock(); report.events.append(Event(ms: Int(Date().timeIntervalSince(started) * 1000), what: what)); lock.unlock()
    }
    private func add(_ k: WritableKeyPath<Report, Int>, _ v: Int) { lock.lock(); report[keyPath: k] += v; lock.unlock() }
}

/// Seconds since Toby last pressed a key (or a modifier), from the HID state: what the put-back waits on.
public func secondsSinceTyping() -> Double {
    min(CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: .keyDown),
        CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: .flagsChanged))
}
