import XCTest
import CoreGraphics
@testable import VScreenCore

final class VerbTests: XCTestCase {
    func testVerbs() {
        XCTAssertEqual(try Verb.parse(["open", "Discord"]).get(), .open(app: "Discord", window: nil))
        XCTAssertEqual(try Verb.parse(["open", "Text", "Edit", "--window", "scratch", "doc"]).get(), .open(app: "Text Edit", window: "scratch doc"))
        XCTAssertEqual(try Verb.parse(["see"]).get(), .see)
        XCTAssertEqual(try Verb.parse(["click", "12"]).get(), .click(target: 12, point: nil, count: 1, right: false))
        XCTAssertEqual(try Verb.parse(["click", "10", "20.5", "--double"]).get(), .click(target: nil, point: CGPoint(x: 10, y: 20.5), count: 2, right: false))
        XCTAssertEqual(try Verb.parse(["type", "Heimdall", "here,", "hi."]).get(), .type(text: "Heimdall here, hi."))
        XCTAssertEqual(try Verb.parse(["key", "cmd+k"]).get(), .key(combo: "cmd+k"))
        XCTAssertEqual(try Verb.parse(["scroll", "4", "up"]).get(), .scroll(target: 4, point: nil, direction: "up", amount: 5))
        XCTAssertEqual(try Verb.parse(["scroll", "down"]).get(), .scroll(target: nil, point: nil, direction: "down", amount: 5))
        XCTAssertEqual(try Verb.parse(["done"]).get(), .done)
    }

    func testWholeCommandInOneArgument() {
        // agents often quote the whole command
        XCTAssertEqual(try Verb.parse(["click 7"]).get(), .click(target: 7, point: nil, count: 1, right: false))
        XCTAssertEqual(try Verb.parse(["type Heimdall here,  two spaces"]).get(), .type(text: "Heimdall here,  two spaces"))
        XCTAssertEqual(try Verb.parse(["key return"]).get(), .key(combo: "return"))
    }

    func testBadVerbsSayWhy() {
        XCTAssertThrowsError(try Verb.parse(["fly"]).get())
        XCTAssertThrowsError(try Verb.parse(["click"]).get())
        XCTAssertThrowsError(try Verb.parse(["key", "hyper+q"]).get())
        XCTAssertThrowsError(try Verb.parse(["type"]).get())
        XCTAssertThrowsError(try Verb.parse(["open"]).get())
        // review finding: these used to trap and kill the server
        XCTAssertThrowsError(try Verb.parse(["scroll", "nan"]).get())
        XCTAssertThrowsError(try Verb.parse(["scroll", "1e300"]).get())
        XCTAssertThrowsError(try Verb.parse(["click", "inf", "3"]).get())
    }
}

final class KeyTests: XCTestCase {
    func testKeys() {
        XCTAssertEqual(Keys.parse("return")?.code, 36)
        XCTAssertEqual(Keys.parse("Esc")?.code, 53)
        let k = Keys.parse("cmd+shift+k")!
        XCTAssertEqual(k.code, 40)
        XCTAssertTrue(k.flags.contains(.maskCommand) && k.flags.contains(.maskShift))
        XCTAssertTrue(Keys.parse("up")!.flags.contains(.maskSecondaryFn))   // arrows carry fn+numpad like real ones
        XCTAssertNil(Keys.parse("cmd+"))
        XCTAssertNil(Keys.parse("banana"))
    }
}

final class TargetTests: XCTestCase {
    let window = CGSize(width: 1280, height: 760)

    func testNumbersInReadingOrderAndDropsJunk() {
        let raw = [
            Target(kind: "link", label: "chat (text channel)", frame: CGRect(x: 90, y: 150, width: 260, height: 32)),
            Target(kind: "button", label: "Go back", frame: CGRect(x: 80, y: 5, width: 20, height: 20)),
            Target(kind: "link", label: "rules (text channel)", frame: CGRect(x: 90, y: 110, width: 260, height: 32)),
            Target(kind: "button", label: "", frame: CGRect(x: 10, y: 10, width: 20, height: 20)),          // unnamed
            Target(kind: "button", label: "tiny", frame: CGRect(x: 10, y: 10, width: 2, height: 2)),          // too small
            Target(kind: "button", label: "off window", frame: CGRect(x: 2000, y: 10, width: 40, height: 40)),
            Target(kind: "field", label: "", frame: CGRect(x: 380, y: 690, width: 600, height: 44), value: ""),  // unnamed field stays
        ]
        let t = Targets.build(raw, window: window)
        XCTAssertEqual(t.map(\.label), ["Go back", "rules (text channel)", "chat (text channel)", ""])
        XCTAssertEqual(t.map(\.id), [1, 2, 3, 4])
    }

    func testMergesNestedSameLabel() {
        // Discord's server icon: four nested groups with one name
        let raw = (0..<4).map { i in Target(kind: "icon", label: "LockedIn", frame: CGRect(x: 17 + i, y: 300, width: 45 - 2 * i, height: 45)) }
        XCTAssertEqual(Targets.build(raw, window: window).count, 1)
    }

    func testCapKeepsPasswordFieldsSoTheWindowIsRefused() {
        var raw = (0..<120).map { i in Target(kind: "button", label: "b\(i)", frame: CGRect(x: 10, y: CGFloat(i) * 6, width: 30, height: 5)) }
        raw.append(Target(kind: "password", label: "", frame: CGRect(x: 380, y: 740, width: 300, height: 15)))
        XCTAssertTrue(Targets.build(raw, window: window, cap: 40).contains { $0.kind == "password" })
    }

    func testCapKeepsFields() {
        var raw = (0..<120).map { i in Target(kind: "button", label: "b\(i)", frame: CGRect(x: 10, y: CGFloat(i) * 6, width: 30, height: 5)) }
        raw.append(Target(kind: "field", label: "Message #chat", frame: CGRect(x: 380, y: 740, width: 600, height: 15)))
        let t = Targets.build(raw, window: window, cap: 40)
        XCTAssertEqual(t.count, 40)
        XCTAssertTrue(t.contains { $0.label == "Message #chat" })
    }

    func testNumbersStayPutAcrossLooks() {
        // review finding: a click that adds a row above used to renumber everything under the agent
        let before = Targets.build([
            Target(kind: "link", label: "rules", frame: CGRect(x: 90, y: 110, width: 200, height: 30)),
            Target(kind: "link", label: "chat", frame: CGRect(x: 90, y: 150, width: 200, height: 30)),
        ], window: window)
        let after = Targets.keepNumbers(previous: before, next: Targets.build([
            Target(kind: "button", label: "New thing", frame: CGRect(x: 90, y: 60, width: 200, height: 30)),
            Target(kind: "link", label: "rules", frame: CGRect(x: 90, y: 110, width: 200, height: 30)),
            Target(kind: "link", label: "chat", frame: CGRect(x: 90, y: 150, width: 200, height: 30)),
        ], window: window))
        XCTAssertEqual(after.first { $0.label == "chat" }?.id, 2)
        XCTAssertEqual(after.first { $0.label == "rules" }?.id, 1)
        XCTAssertEqual(after.first { $0.label == "New thing" }?.id, 3)
    }

    func testPasswordFieldsAreTheirOwnKindAndKeepUnnamed() {
        // Heimdall refuses any window with a password field: the helper must name one as such, named or not.
        XCTAssertEqual(Labels.kind(role: "AXTextField", subrole: "AXSecureTextField"), "password")
        let t = Targets.build([Target(kind: "password", label: "", frame: CGRect(x: 10, y: 10, width: 200, height: 24))], window: window)
        XCTAssertEqual(t.count, 1)
        XCTAssertEqual(Focus(kind: "field", label: "Message #chat", value: "hi").phrase, "field \"Message #chat\" = \"hi\"")
        XCTAssertEqual(Focus(kind: "password", label: "Password", value: nil).phrase, "password \"Password\"")
    }

    func testLabelsClean() {
        XCTAssertEqual(Labels.clean("Search LockedIn\u{FEFF}\n\n"), "Search LockedIn")
        XCTAssertEqual(Labels.clean("a   b\tc"), "a b c")
        XCTAssertEqual(Labels.clean(String(repeating: "x", count: 100), max: 10).count, 10)
        XCTAssertEqual(Labels.kind(role: "AXRadioButton", subrole: "AXTabButton"), "tab")
        XCTAssertNil(Labels.kind(role: "AXGroup", subrole: nil))
        XCTAssertTrue(Labels.isIconSized(CGSize(width: 45, height: 45)))
        XCTAssertFalse(Labels.isIconSized(CGSize(width: 260, height: 32)))
    }
}

final class ChangeTests: XCTestCase {
    func t(_ id: Int, _ kind: String, _ label: String, _ value: String? = nil) -> Target {
        Target(id: id, kind: kind, label: label, frame: CGRect(x: 0, y: CGFloat(id) * 20, width: 10, height: 10), value: value)
    }

    func testSaysWhatChanged() {
        let a = Look(title: "#rules | LockedIn - Discord", focus: nil, targets: [t(1, "link", "rules"), t(2, "button", "Vim Diesel")], imageHash: 1)
        let b = Look(title: "#chat | LockedIn - Discord", focus: "field \"Message #chat\" = \"\"",
                     targets: [t(1, "link", "rules"), t(2, "field", "Message #chat", "")], imageHash: 2)
        let lines = Changes.describe(before: a, after: b)
        XCTAssertEqual(lines[0], "title: \"#rules | LockedIn - Discord\" → \"#chat | LockedIn - Discord\"")
        XCTAssertTrue(lines.contains("focus: field \"Message #chat\" = \"\""))
        XCTAssertTrue(lines.contains { $0.hasPrefix("new: 2 field \"Message #chat\"") })
        XCTAssertTrue(lines.contains("gone: \"Vim Diesel\""))
    }

    func testValueChangeAndNothing() {
        let a = Look(title: "x", focus: nil, targets: [t(1, "field", "Message", "")], imageHash: 5)
        let b = Look(title: "x", focus: nil, targets: [t(1, "field", "Message", "Heimdall here")], imageHash: 6)
        XCTAssertEqual(Changes.describe(before: a, after: b), ["1 field \"Message\" now \"Heimdall here\""])
        XCTAssertEqual(Changes.describe(before: a, after: a), ["nothing changed on screen"])
        let c = Look(title: "x", focus: nil, targets: a.targets, imageHash: 9)
        XCTAssertEqual(Changes.describe(before: a, after: c), ["the picture changed; no control was added or removed"])
    }
}

final class GeometryTests: XCTestCase {
    func testMapping() {
        let m = Mapping(windowSize: CGSize(width: 1728, height: 770), maxWidth: 1280)
        XCTAssertEqual(m.imageSize.width, 1280)
        let p = m.toWindow(CGPoint(x: 640, y: 100))
        XCTAssertEqual(p.x, 864, accuracy: 0.01)
        XCTAssertEqual(m.toImage(p).y, 100, accuracy: 0.01)
        XCTAssertFalse(m.contains(imagePoint: CGPoint(x: 1300, y: 10)))
        XCTAssertEqual(Mapping(windowSize: CGSize(width: 800, height: 600), maxWidth: 1280).scale, 1)   // never upscales
    }

    func testWorkScreenSitsOffTheTopRightCorner() {
        let main = CGRect(x: 0, y: 0, width: 1728, height: 1117)
        XCTAssertEqual(Placement.origin(existing: [main], size: CGSize(width: 1280, height: 800)), CGPoint(x: 1728, y: -800))
        let left = CGRect(x: -1920, y: 0, width: 1920, height: 1080)
        XCTAssertEqual(Placement.origin(existing: [main, left], size: CGSize(width: 1280, height: 800)), CGPoint(x: 1728, y: -800))
        XCTAssertFalse(Placement.sharesEdge(CGRect(x: 1728, y: -800, width: 1280, height: 800), with: [main]))   // corner only
        XCTAssertTrue(Placement.sharesEdge(CGRect(x: 1728, y: 0, width: 1280, height: 800), with: [main]))       // beside it
    }
}
