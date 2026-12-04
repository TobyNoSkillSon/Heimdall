import XCTest
import CoreGraphics
@testable import VScreenCore

/// The safety rules added after the 14 Nov freeze, without making any display.
final class SafetyTests: XCTestCase {
    func testFiveAtOnceAndTheSixthWaitsItsTurn() {
        XCTAssertEqual(Limits.maxScreens, 5, "Five at most")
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
