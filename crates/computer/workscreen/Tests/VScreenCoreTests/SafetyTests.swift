import XCTest
import CoreGraphics
@testable import VScreenCore

/// The safety rules added after the 14 Nov freeze, without making any display.
final class SafetyTests: XCTestCase {
    func testFiveAtOnceAndTheSixthWaitsItsTurn() {
        XCTAssertEqual(Limits.maxScreens, 5, "Toby, 14 Nov 11:00: five at most")
        let a = Admission(capacity: 5)
        for i in 1...5 { XCTAssertTrue(a.acquire("app\(i)", timeout: 0.1)) }
        XCTAssertEqual(a.state.holding, 5)
        // the sixth waits, then gets the first screen freed
        let got = expectation(description: "sixth admitted")
        DispatchQueue.global().async {
            XCTAssertTrue(a.acquire("app6", timeout: 5))
            got.fulfill()
        }
        usleep(200_000)
        XCTAssertEqual(a.state.waiting, 1)
        a.release("app3")
        wait(for: [got], timeout: 3)
        XCTAssertEqual(a.state.holding, 5)
        XCTAssertEqual(a.state.waiting, 0)
    }

    func testWaitersAreServedInOrderAndTimeOutCleanly() {
        let a = Admission(capacity: 1)
        XCTAssertTrue(a.acquire("first", timeout: 0.1))
        var order: [String] = []
        let lock = NSLock()
        let done = expectation(description: "both")
        done.expectedFulfillmentCount = 2
        for name in ["second", "third"] {
            DispatchQueue.global().async {
                if a.acquire(name, timeout: 5) {
                    lock.lock(); order.append(name); lock.unlock()
                    usleep(50_000)
                    a.release(name)
                }
                done.fulfill()
            }
            usleep(100_000)   // second joins the line before third
        }
        a.release("first")
        wait(for: [done], timeout: 5)
        XCTAssertEqual(order, ["second", "third"])
        // a waiter that runs out of time leaves the line and frees nobody else's turn
        XCTAssertTrue(a.acquire("holder", timeout: 0.1))
        XCTAssertFalse(a.acquire("late", timeout: 0.2))
        XCTAssertEqual(a.state.waiting, 0)
        // the same key asking again keeps its screen
        XCTAssertTrue(a.acquire("holder", timeout: 0.1))
    }

    func testMainDisplayDifferencesAreNamed() {
        let m = MainDisplay(id: 1, width: 1728, height: 1117, pixelWidth: 3456, pixelHeight: 2234, refresh: 120, x: 0, y: 0, mirrored: false)
        XCTAssertEqual(m.differences(to: m), [])
        var moved = m; moved.x = 1280
        XCTAssertEqual(moved.differences(to: m), ["its position changed"])
        var mirrored = m; mirrored.mirrored = true
        XCTAssertEqual(m.differences(to: mirrored), ["its mirroring changed"])
        var other = m; other.id = 7
        XCTAssertEqual(m.differences(to: other).first, "the main display changed (1 → 7)")
    }

    func testHealthNeedsThreeQuickAnswersInARow() {
        XCTAssertFalse(Health.healthy([10, 12]))
        XCTAssertTrue(Health.healthy([900, 10, 12, 11]))
        XCTAssertFalse(Health.healthy([10, 12, 400]))
    }

    func testFiveScreensStairUpFromTheCornerTouchingOnlyCorners() {
        let main = CGRect(x: 0, y: 0, width: 1728, height: 1117)
        var all = [main]
        for _ in 1...5 {
            let o = Placement.origin(existing: all, size: CGSize(width: 1280, height: 800))
            let r = CGRect(origin: o, size: CGSize(width: 1280, height: 800))
            XCTAssertFalse(Placement.sharesEdge(r, with: all), "\(r) shares an edge")
            XCTAssertFalse(r.intersects(main))
            all.append(r)
        }
    }
}

final class WindowRecoveryTests: XCTestCase {
    func testAdmissionRequiresSameWindowAndOriginalPlacement() {
        let frame = CGRect(x: 10, y: 20, width: 800, height: 600)
        func snapshot(_ id: UInt32 = 9, _ rect: CGRect? = nil, spaces: [UInt64] = [3], full: Bool = false) -> WindowRecovery.Snapshot {
            .init(id: id, frame: rect ?? frame, spaces: spaces, fullScreen: full)
        }
        let requested = snapshot()
        XCTAssertTrue(requested.matches(snapshot(), sameElement: true))
        XCTAssertFalse(requested.matches(snapshot(), sameElement: false))
        for changed in [snapshot(10), snapshot(9, frame.offsetBy(dx: 1, dy: 0)),
                        snapshot(spaces: [4]), snapshot(full: true)] {
            XCTAssertFalse(requested.matches(changed, sameElement: true))
        }
        let missing = snapshot(9, .zero)
        XCTAssertFalse(missing.matches(missing, sameElement: true))
    }

    func testRestoreAndFailedOpenRollbackRespectTakeover() {
        func allowed(front: Int32 = 8, active: Bool = false, hidden: Bool = false, same: Bool = true,
                     onWork: Bool = true, rollback: Bool = false, full: Bool = false, paused: Bool = true) -> Bool {
            WindowRecovery.canRestore(target: 7, front: front, active: active, hidden: hidden,
                                      sameWindow: same, onWorkScreen: onWork, rollingBackOpen: rollback,
                                      fullScreen: full, typingPaused: paused)
        }
        XCTAssertTrue(allowed(paused: false))
        XCTAssertTrue(allowed(full: true))
        XCTAssertFalse(allowed(onWork: false))
        XCTAssertFalse(allowed(onWork: false, rollback: true, full: true))
        XCTAssertFalse(allowed(onWork: false, rollback: true))
        XCTAssertFalse(allowed(rollback: true, paused: false))
        XCTAssertTrue(allowed(rollback: true))
        for rollback in [false, true] {
            XCTAssertFalse(allowed(front: 7, rollback: rollback))
            XCTAssertFalse(allowed(front: 0, rollback: rollback))
            XCTAssertFalse(allowed(active: true, rollback: rollback))
            XCTAssertFalse(allowed(hidden: true, rollback: rollback))
            XCTAssertFalse(allowed(same: false, rollback: rollback))
            XCTAssertFalse(allowed(rollback: rollback, full: true, paused: false))
        }
    }

    func testReusedPidOrUnknownOwnerCannotAuthorizeRepair() {
        XCTAssertTrue(WindowRecovery.sameOwner(saved: 42, current: 42, name: "A", running: "A"))
        XCTAssertFalse(WindowRecovery.sameOwner(saved: 42, current: 43, name: "A", running: "A"))
        XCTAssertFalse(WindowRecovery.sameOwner(saved: 42, current: 42, name: "A", running: "Game"))
        XCTAssertFalse(WindowRecovery.sameOwner(saved: nil, current: nil, name: "A", running: "A"))
    }
    func testOnlyVerifiedBackgroundWindowCanMove() {
        for (front, active, hidden) in [(7,false,false), (0,false,false), (8,true,false), (8,false,true)] {
            XCTAssertFalse(WindowRecovery.background(target: 7, front: Int32(front), active: active, hidden: hidden))
        }
        XCTAssertTrue(WindowRecovery.background(target: 7, front: 8, active: false, hidden: false))
    }
}

extension SafetyTests {
    func testControl14NeverReactivateOldAppAfterUserSwitchesToGame() {
        var guardState = WindowRecovery.FocusGuard()
        XCTAssertTrue(guardState.shouldRestore(front: 2, target: 2, baseline: 1))
        XCTAssertFalse(guardState.shouldRestore(front: 3, target: 2, baseline: 1))
        XCTAssertFalse(guardState.shouldRestore(front: 2, target: 2, baseline: 1))
    }

    func testControl14ForegroundGameAndBorderlessWindow() {
        let main = CGRect(x: 0, y: 0, width: 1440, height: 900)
        let small = main.insetBy(dx: 20, dy: 20)
        for name in ["Democracy4.exe", "Democracy 4", "Sikarugir", "wine64-preloader", "wine", "wine64"] {
            XCTAssertTrue(WindowRecovery.protectedFront(name: name, frames: [small], main: main), name)
        }
        XCTAssertTrue(WindowRecovery.protectedFront(name: "Other", frames: [small], main: main,
                                                    executablePath: "/Applications/Sikarugir.app/Contents/SharedSupport/wine/bin/wine"))
        XCTAssertTrue(WindowRecovery.protectedFront(name: "Other", frames: [small], main: main,
                                                    executablePath: "/SteamApps/common/Test/Test"))
        XCTAssertFalse(WindowRecovery.protectedFront(name: "Wine Notes", frames: [small], main: main,
                                                     executablePath: "/tmp/Democracy4.exe.log"))
        XCTAssertTrue(WindowRecovery.protectedFront(name: "Unknown", frames: [small, main], main: main))
        XCTAssertFalse(WindowRecovery.protectedFront(name: "Editor", frames: [small], main: main))
    }

    // Bug note 2026-12-13T21-59-57: Sikarugir runs plain wine, windowed, with no preloader.
    func testWindowedPlainWineGameIsProtectedButLookalikesAreNot() {
        let main = CGRect(x: 0, y: 0, width: 1440, height: 900)
        let small = main.insetBy(dx: 20, dy: 20)
        for name in ["wine", "Wine", " wine "] {
            XCTAssertTrue(WindowRecovery.protectedFront(name: name, frames: [small], main: main), name)
        }
        for name in ["Winery", "wineserver", "Twine", "Editor"] {
            XCTAssertFalse(WindowRecovery.protectedFront(name: name, frames: [small], main: main), name)
        }
    }

    func testGameInBackgroundAndSwitchDuringHideAreProtected() {
        XCTAssertTrue(WindowRecovery.gameProcess(name: "Democracy 4"))
        XCTAssertTrue(WindowRecovery.gameProcess(name: "Wrapper", executablePath: "/Applications/Sikarugir.app/Contents/MacOS/wine"))
        XCTAssertFalse(WindowRecovery.gameProcess(name: "Wine Notes"))
        for (front, active, protected, expected) in [(12, false, false, true), (12, true, false, false),
                (12, false, true, false), (13, false, false, false), (11, false, false, false), (0, false, false, false)] {
            XCTAssertEqual(WindowRecovery.mayChangeFullScreen(target: 11, expectedFront: 12, front: Int32(front),
                                                              active: active, protected: protected), expected)
        }
    }

    func testControl14InspectionRequiresPIDAndNormalWindow() throws {
        XCTAssertEqual(try Verb.parse(["inspect", "42", "Test App"]).get(), .inspect(pid: 42, app: "Test App"))
        XCTAssertThrowsError(try Verb.parse(["inspect", "-1", "Test App"]).get())
        XCTAssertThrowsError(try Verb.parse(["inspect", "Test App"]).get())
        func allowed(_ full: Bool, _ spaces: [UInt64], _ minimized: Bool?) -> Bool {
            let w = WindowRecovery.Snapshot(id: 5, frame: CGRect(x: 0, y: 0, width: 800, height: 480),
                                            spaces: spaces, fullScreen: full)
            return WindowRecovery.canInspect(w, mainSpace: 7, minimized: minimized)
        }
        XCTAssertTrue(allowed(false, [7], false))
        XCTAssertFalse(allowed(true, [7], false))
        XCTAssertFalse(allowed(false, [8], false))
        XCTAssertFalse(allowed(false, [], false))
        XCTAssertFalse(allowed(false, [7], true))
        XCTAssertFalse(allowed(false, [7], nil))
    }
}

extension SafetyTests {
    func testControl14RestoreRequiresSafeForegroundAndOriginalDesktop() {
        func allowed(_ spaces: [UInt64], _ current: UInt64, full: Bool = false, game: Bool = false) -> Bool {
            WindowRecovery.safeDestination(fullScreen: full, spaces: spaces, mainSpace: current, protected: game)
        }
        XCTAssertTrue(allowed([7], 7))
        XCTAssertFalse(allowed([7], 7, game: true))
        XCTAssertFalse(allowed([7], 8))
        XCTAssertFalse(allowed([], 7))
        XCTAssertFalse(allowed([0], 0))
        XCTAssertFalse(allowed([7, 8], 7))
        XCTAssertTrue(allowed([7], 8, full: true))
        XCTAssertFalse(allowed([7], 8, full: true, game: true))
    }

    func testControl14RollbackRequiresInspectionToken() throws {
        let token = UUID()
        XCTAssertEqual(try Verb.parse(["rollback-inspection", token.uuidString]).get(), .rollbackInspection(token))
        XCTAssertThrowsError(try Verb.parse(["rollback-inspection"]).get())
        XCTAssertThrowsError(try Verb.parse(["rollback-inspection", "done"]).get())
    }
}

extension SafetyTests {
    func testControl14ShutdownWakesAdmissionAndRejectsQueuedWork() {
        let a = Admission(capacity: 1)
        XCTAssertTrue(a.acquire("held", timeout: 0))
        let released = expectation(description: "blocked admission cancelled")
        DispatchQueue.global().async {
            XCTAssertFalse(a.acquire("waiting", timeout: 30))
            released.fulfill()
        }
        let deadline = Date().addingTimeInterval(1)
        while a.state.waiting == 0 && Date() < deadline { usleep(1_000) }
        XCTAssertEqual(a.state.waiting, 1)
        a.shutdown()
        wait(for: [released], timeout: 1)
        XCTAssertTrue(a.stopping)
        XCTAssertEqual(a.state.waiting, 0)
        XCTAssertEqual(a.state.holding, 1)
        a.release("held")
        XCTAssertFalse(a.acquire("queued", timeout: 0))
    }

    func testControl14MatchingUUIDStillRequiresFreshControlsAndFocus() {
        var observation = Observation()
        let id = observation.publish(freshInspection: nil)
        XCTAssertTrue(observation.begin(.key(combo: "return"), expected: id))
        func state(control: Int = 1, focused: Int? = 2, label: String = "Save",
                   focusKind: String = "field", x: CGFloat = 10, verified: Bool = true) -> InputState<Int> {
            let target = Target(kind: "button", label: label, frame: CGRect(x: x, y: 20, width: 40, height: 20))
            let focus = focused.map { _ in Focus(kind: focusKind, label: "Draft", value: nil) }
            return InputState(frame: CGRect(x: 0, y: 0, width: 800, height: 600), title: "Editor",
                              targets: [target], elements: [control], focus: focus,
                              focusedElement: focused, verified: verified)
        }
        let picture = state()
        XCTAssertTrue(picture.permitsInput(with: state()))
        for fresh in [state(control: 3), state(focused: 3), state(focused: nil),
                      state(label: "Buy"), state(focusKind: "password"), state(x: 20), state(verified: false)] {
            XCTAssertFalse(picture.permitsInput(with: fresh))
        }
        XCTAssertFalse(state(verified: false).permitsInput(with: state(verified: false)))
        XCTAssertFalse(observation.begin(.key(combo: "return"), expected: id))
    }

    func testControl14FailedReuseRetiresPictureButPreservesRollback() {
        var state = Observation()
        let token = UUID()
        let old = state.publish(freshInspection: token)
        XCTAssertTrue(state.begin(.inspect(pid: 7, app: "Editor"), expected: nil))
        // Refusal or throw before publishing a replacement.
        XCTAssertNil(state.id)
        XCTAssertEqual(state.rollback, token)
        XCTAssertFalse(state.begin(.key(combo: "return"), expected: old))
        let new = state.publish(freshInspection: nil)
        XCTAssertNil(state.rollback)
        XCTAssertNotEqual(new, old)
        let input: [Verb] = [.click(target: 1, point: nil, count: 1, right: false),
                             .click(target: nil, point: .zero, count: 1, right: false),
                             .scroll(target: 1, point: nil, direction: "up", amount: 1),
                             .type(text: "hello"), .key(combo: "return")]
        for verb in input {
            XCTAssertFalse(state.begin(verb, expected: old))
            XCTAssertFalse(state.begin(verb, expected: nil))
        }
        XCTAssertTrue(state.begin(input[0], expected: new))
        XCTAssertFalse(state.begin(input[0], expected: new))
    }

    func testControl14MovedWindowSurvivesTemporaryForegroundLoss() {
        XCTAssertFalse(WindowRecovery.canRestore(target: 7, front: 7, active: true, hidden: false,
            sameWindow: true, onWorkScreen: true, rollingBackOpen: false, fullScreen: false, typingPaused: true))
        XCTAssertTrue(WindowRecovery.deferReturn(force: false, ownerAlive: true, sameWindow: true, onWorkScreen: true))
        XCTAssertFalse(WindowRecovery.deferReturn(force: false, ownerAlive: true, sameWindow: false, onWorkScreen: true))
        XCTAssertFalse(WindowRecovery.deferReturn(force: true, ownerAlive: true, sameWindow: true, onWorkScreen: true))
        XCTAssertTrue(WindowRecovery.canRestore(target: 7, front: 8, active: false, hidden: false,
            sameWindow: true, onWorkScreen: true, rollingBackOpen: false, fullScreen: false, typingPaused: true))
    }
}
