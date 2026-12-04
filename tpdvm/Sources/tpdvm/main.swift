import ArgumentParser
import Darwin
import Foundation
import TPDWire

struct TPDVM: ParsableCommand {
    static let configuration = CommandConfiguration(
        commandName: "tpdvm",
        abstract: "macOS guest VMs for tpd development (~/.tpd/vms).",
        subcommands: [IPSW.self, Create.self, Run.self, Exec.self, Input.self, Clone.self, Remove.self, List.self]
    )
}

struct IPSW: ParsableCommand {
    static let configuration = CommandConfiguration(abstract: "Download the latest restore image this host supports into ~/.tpd/ipsw.")

    func run() throws {
        print(try Installer.fetchLatestIPSW().path)
    }
}

struct Create: ParsableCommand {
    static let configuration = CommandConfiguration(abstract: "Install macOS from a restore image into a new VM.")

    @Argument var name: String
    @Option(help: "Path to a .ipsw restore image.") var ipsw: String
    @Option(help: "CPU count (default: half the host cores).") var cpus: Int?
    @Option(name: .customLong("memory-gb")) var memoryGB: UInt64 = 8
    @Option(name: .customLong("disk-gb"), help: "Sparse disk size.") var diskGB: UInt64 = 80

    func run() throws {
        let bundle = try VMBundle(name: name)
        try Installer.create(bundle, ipsw: URL(fileURLWithPath: ipsw), cpus: cpus, memoryGB: memoryGB, diskGB: diskGB)
        print("created '\(name)'; boot it with: tpdvm run \(name)")
    }
}

struct Run: ParsableCommand {
    static let configuration = CommandConfiguration(abstract: "Boot a VM in a window (or headless) until it shuts down.")

    @Argument var name: String
    @Flag(help: "Boot into macOS Recovery.") var recovery = false
    @Flag(help: "No window; stop with Ctrl-C.") var headless = false
    @Flag(help: "Boot a throwaway copy-on-write clone, deleted when it stops.") var clone = false

    func run() throws {
        let source = try VMBundle(name: name)
        try source.requireExisting()
        var bundle = source
        var cleanup: (Int32) -> Void = { _ in }
        if clone {
            bundle = try VMBundle(name: "\(name)-\(String(UInt32.random(in: 0x1000 ... 0xFFFF), radix: 16))")
            try source.clone(to: bundle)
            print("ephemeral clone '\(bundle.name)'")
            let ephemeral = bundle
            cleanup = { _ in try? FileManager.default.removeItem(at: ephemeral.url) }
        }
        let held = try bundle.lock()
        _ = held // released when the process exits
        try Runner(bundle: bundle, recovery: recovery, headless: headless, onExit: cleanup).run()
    }
}

struct Exec: ParsableCommand {
    static let configuration = CommandConfiguration(
        abstract: "Run a command as root in a running VM through tpd-guestd.",
        discussion: "Example: tpdvm exec golden -- csrutil status"
    )

    @Argument var name: String
    @Argument(parsing: .postTerminator) var command: [String]

    func run() throws {
        guard !command.isEmpty else { throw ValidationError("missing command after --") }
        let bundle = try VMBundle(name: name)
        try bundle.requireExisting()
        guard bundle.isRunning else { throw HarnessError("VM '\(name)' is not running") }
        let fd = try UnixSocket.connect(bundle.controlSocket.path)
        defer { close(fd) }
        let status = try ExecClient.run(ExecRequest(argv: command), over: FrameChannel(fd: fd), stdout: STDOUT_FILENO, stderr: STDERR_FILENO)
        if status != 0 { throw ExitCode(status) }
    }
}

struct Input: ParsableCommand {
    static let configuration = CommandConfiguration(
        abstract: "Send keyboard and mouse input to a running windowed VM.",
        discussion: """
        Actions run in order: `type <text>`, `key <combo>` (e.g. super+shift+return), `move <x> <y>`,
        `click <x> <y>` (guest display pixels), `sleep <ms>`.
        Example: tpdvm input golden-1a2b click 400 300 type hello key super+return
        """
    )

    @Argument var name: String
    @Argument(parsing: .captureForPassthrough) var actions: [String]

    func run() throws {
        let bundle = try VMBundle(name: name)
        try bundle.requireExisting()
        guard bundle.isRunning else { throw HarnessError("VM '\(name)' is not running") }
        let fd = try UnixSocket.connect(bundle.inputSocket.path)
        let socket = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        var replies = Data()
        func send(_ lines: [String]) throws {
            for line in lines {
                socket.write(Data((line + "\n").utf8))
                while !replies.contains(UInt8(ascii: "\n")) {
                    let chunk = socket.availableData
                    guard !chunk.isEmpty else { throw HarnessError("input socket closed") }
                    replies.append(chunk)
                }
                let newline = replies.firstIndex(of: UInt8(ascii: "\n"))!
                let reply = String(decoding: replies[replies.startIndex ..< newline], as: UTF8.self)
                replies.removeSubrange(replies.startIndex ... newline)
                guard reply == "ok" else { throw HarnessError("\(line): \(reply)") }
                usleep(15_000) // let the guest see distinct events
            }
        }
        var rest = actions[...]
        func next(_ what: String) throws -> String {
            guard let value = rest.popFirst() else { throw ValidationError("missing \(what)") }
            return value
        }
        while let action = rest.popFirst() {
            switch action {
            case "type": try send(InputScript.type(next("text")))
            case "key": try send(InputScript.combo(next("key combo")))
            case "move", "click":
                let x = try next("x"), y = try next("y")
                try send(["mouse move \(x) \(y)"] + (action == "click" ? ["mouse down \(x) \(y)", "mouse up \(x) \(y)"] : []))
            case "sleep":
                guard let ms = UInt32(try next("milliseconds")) else { throw ValidationError("sleep needs milliseconds") }
                usleep(ms * 1000)
            default:
                throw ValidationError("unknown action '\(action)'")
            }
        }
    }
}

struct Clone: ParsableCommand {
    static let configuration = CommandConfiguration(abstract: "Copy-on-write clone a stopped VM (new machine identifier and MAC).")

    @Argument var source: String
    @Argument var destination: String

    func run() throws {
        try VMBundle(name: source).clone(to: VMBundle(name: destination))
    }
}

struct Remove: ParsableCommand {
    static let configuration = CommandConfiguration(commandName: "rm", abstract: "Delete a stopped VM.")

    @Argument var name: String

    func run() throws {
        try VMBundle(name: name).remove()
    }
}

struct List: ParsableCommand {
    static let configuration = CommandConfiguration(abstract: "List VMs.")

    func run() throws {
        for bundle in try VMBundle.all() {
            let config = try bundle.loadConfig()
            print("\(bundle.name)\t\(bundle.isRunning ? "running" : "stopped")\t\(config.cpuCount) CPU\t\(config.memorySizeGB) GB\t\(config.macAddress)")
        }
    }
}

// `run` prints status lines (the ephemeral clone name) that scripts read while it keeps running.
setvbuf(stdout, nil, _IOLBF, 0)
TPDVM.main()
