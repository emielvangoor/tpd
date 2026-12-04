import AppKit
import Foundation
import Virtualization

/// Synthetic keyboard and mouse input for a windowed VM, so input tests are scriptable.
///
/// `tpdvm run` serves `input.sock`; each line is one command and gets one reply line (`ok` or
/// `error <reason>`). Events are delivered straight to the VZVirtualMachineView, which forwards
/// them to the guest's USB keyboard and pointer. Coordinates are guest display pixels.
///
///     key <macKeyCode> down|up <modifierFlagsRawValue>
///     flags <macKeyCode> <modifierFlagsRawValue>      (modifier key pressed or released)
///     mouse move|down|up <x> <y>
enum InputCommand {
    static func perform(_ line: String, on view: VZVirtualMachineView) -> String {
        let words = line.split(separator: " ").map(String.init)
        guard let window = view.window else { return "error VM has no window" }
        switch words.first {
        case "key" where words.count == 4:
            guard let code = UInt16(words[1]), let raw = UInt(words[3]), ["down", "up"].contains(words[2]) else {
                return "error bad key command"
            }
            guard let event = NSEvent.keyEvent(
                with: words[2] == "down" ? .keyDown : .keyUp, location: .zero,
                modifierFlags: NSEvent.ModifierFlags(rawValue: raw), timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: window.windowNumber, context: nil, characters: "", charactersIgnoringModifiers: "",
                isARepeat: false, keyCode: code
            ) else { return "error cannot create key event" }
            words[2] == "down" ? view.keyDown(with: event) : view.keyUp(with: event)
        case "flags" where words.count == 3:
            guard let code = UInt16(words[1]), let raw = UInt(words[2]) else { return "error bad flags command" }
            guard let event = NSEvent.keyEvent(
                with: .flagsChanged, location: .zero, modifierFlags: NSEvent.ModifierFlags(rawValue: raw),
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber, context: nil,
                characters: "", charactersIgnoringModifiers: "", isARepeat: false, keyCode: code
            ) else { return "error cannot create flags event" }
            view.flagsChanged(with: event)
        case "mouse" where words.count == 4:
            guard let x = Double(words[2]), let y = Double(words[3]) else { return "error bad mouse command" }
            // Guest pixels to window points: the guest display follows the window's backing size.
            let scale = window.backingScaleFactor
            let local = NSPoint(x: x / scale, y: view.isFlipped ? y / scale : view.bounds.height - y / scale)
            let location = view.convert(local, to: nil)
            let type: NSEvent.EventType
            switch words[1] {
            case "move": type = .mouseMoved
            case "down": type = .leftMouseDown
            case "up": type = .leftMouseUp
            default: return "error mouse action must be move, down or up"
            }
            guard let event = NSEvent.mouseEvent(
                with: type, location: location, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: 1,
                pressure: type == .leftMouseDown ? 1 : 0
            ) else { return "error cannot create mouse event" }
            switch type {
            case .mouseMoved: view.mouseMoved(with: event)
            case .leftMouseDown: view.mouseDown(with: event)
            default: view.mouseUp(with: event)
            }
        default:
            return "error unknown command: \(line)"
        }
        return "ok"
    }
}

/// Host side of `tpdvm input`: turns readable actions into input.sock lines.
enum InputScript {
    /// macOS virtual key codes (ANSI layout) by name or character.
    static let keyCodes: [String: UInt16] = {
        var codes: [String: UInt16] = [
            "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11, "q": 12,
            "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19, "3": 20, "4": 21, "6": 22, "5": 23,
            "=": 24, "9": 25, "7": 26, "-": 27, "8": 28, "0": 29, "]": 30, "o": 31, "u": 32, "[": 33, "i": 34,
            "p": 35, "l": 37, "j": 38, "'": 39, "k": 40, ";": 41, "\\": 42, ",": 43, "/": 44, "n": 45, "m": 46,
            ".": 47, "`": 50, " ": 49,
            "return": 36, "tab": 48, "space": 49, "backspace": 51, "escape": 53,
            "left": 123, "right": 124, "down": 125, "up": 126,
        ]
        codes["\n"] = 36
        return codes
    }()

    /// Modifier name: (key code, flags). Each includes the left-side device-dependent bit
    /// (NX_DEVICEL*KEYMASK); without it VZVirtualMachineView does not press the modifier key.
    static let modifiers: [String: (UInt16, NSEvent.ModifierFlags)] = [
        "super": (55, NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.command.rawValue | 0x08)),
        "cmd": (55, NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.command.rawValue | 0x08)),
        "shift": (56, NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.shift.rawValue | 0x02)),
        "alt": (58, NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.option.rawValue | 0x20)),
        "ctrl": (59, NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.control.rawValue | 0x01)),
    ]

    /// Lines for `combo` such as "super+shift+return".
    static func combo(_ combo: String) throws -> [String] {
        let parts = combo.lowercased().split(separator: "+").map(String.init)
        guard let keyName = parts.last, let key = keyCodes[keyName] else {
            throw HarnessError("unknown key in '\(combo)'")
        }
        var lines: [String] = []
        var flags: NSEvent.ModifierFlags = []
        var pressed: [(UInt16, NSEvent.ModifierFlags)] = []
        for name in parts.dropLast() {
            guard let modifier = modifiers[name] else { throw HarnessError("unknown modifier '\(name)'") }
            flags.insert(modifier.1)
            pressed.append(modifier)
            lines.append("flags \(modifier.0) \(flags.rawValue)")
        }
        lines.append("key \(key) down \(flags.rawValue)")
        lines.append("key \(key) up \(flags.rawValue)")
        for modifier in pressed.reversed() {
            flags.remove(modifier.1)
            lines.append("flags \(modifier.0) \(flags.rawValue)")
        }
        return lines
    }

    static func type(_ text: String) throws -> [String] {
        var lines: [String] = []
        for character in text {
            let lower = String(character).lowercased()
            guard keyCodes[lower] != nil else { throw HarnessError("cannot type '\(character)'") }
            let name = lower == " " ? "space" : lower == "\n" ? "return" : lower
            lines += try combo(character.isUppercase ? "shift+\(name)" : name)
        }
        return lines
    }
}
