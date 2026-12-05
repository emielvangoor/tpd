import AppKit
import Foundation
import TPDWire
import Virtualization

/// Boots one VM and keeps it running until the guest stops, the window closes or tpdvm gets
/// SIGINT/SIGTERM. While running it serves `control.sock`: each connection is bridged to
/// tpd-guestd on the guest's vsock port. A windowed VM also serves `input.sock` (see Input.swift).
final class Runner: NSObject, VZVirtualMachineDelegate, NSWindowDelegate {
    private let bundle: VMBundle
    private let recovery: Bool
    private let headless: Bool
    private let onExit: (Int32) -> Void
    private var configuration: VZVirtualMachineConfiguration!
    private var machine: VZVirtualMachine!
    private var window: NSWindow?
    private var view: VZVirtualMachineView?
    private var signalSources: [DispatchSourceSignal] = []
    private var stopRequested = false

    init(bundle: VMBundle, recovery: Bool, headless: Bool, onExit: @escaping (Int32) -> Void) {
        self.bundle = bundle
        self.recovery = recovery
        self.headless = headless
        self.onExit = onExit
    }

    /// Never returns: the process exits when the VM stops.
    func run() throws -> Never {
        try FileManager.default.createDirectory(at: Paths.share, withIntermediateDirectories: true)
        configuration = try bundle.makeConfiguration()
        machine = VZVirtualMachine(configuration: configuration)
        machine.delegate = self

        let app = NSApplication.shared
        app.setActivationPolicy(headless ? .prohibited : .regular)
        if !headless { openWindow() }
        installSignalHandlers()
        try serveControlSocket()
        if !headless { try serveInputSocket() }

        let options = VZMacOSVirtualMachineStartOptions()
        options.startUpFromMacOSRecovery = recovery
        machine.start(options: options) { [self] error in
            if let error {
                fputs("tpdvm: start failed: \(error)\n", stderr)
                finish(1)
            }
            print("'\(bundle.name)' running\(recovery ? " in recovery" : "")")
        }
        app.run()
        fatalError("NSApplication.run returned")
    }

    private func openWindow() {
        let view = VZVirtualMachineView()
        view.virtualMachine = machine
        view.capturesSystemKeys = true
        // The guest keeps the display size it booted with (Configuration.swift): the window shows
        // it at the screen's scale, 1:1 in fullscreen.
        view.automaticallyReconfiguresDisplay = false
        // makeConfiguration made exactly one display, sized by this screen.
        let scale = NSScreen.screens[0].backingScaleFactor
        let display = (configuration.graphicsDevices[0] as! VZMacGraphicsDeviceConfiguration).displays[0]
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0,
                                width: CGFloat(display.widthInPixels) / scale,
                                height: CGFloat(display.heightInPixels) / scale),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = "tpdvm: \(bundle.name)\(recovery ? " (recovery)" : "")"
        window.contentView = view
        window.delegate = self
        window.center()
        window.makeKeyAndOrderFront(nil)
        NSApplication.shared.activate()
        self.window = window
        self.view = view
    }

    private func installSignalHandlers() {
        for signalNumber in [SIGINT, SIGTERM] {
            signal(signalNumber, SIG_IGN)
            let source = DispatchSource.makeSignalSource(signal: signalNumber, queue: .main)
            source.setEventHandler { [self] in stop() }
            source.resume()
            signalSources.append(source)
        }
    }

    /// First request asks the guest to shut down; a second request, or 20 s without shutdown,
    /// powers the VM off.
    private func stop() {
        if stopRequested || !machine.canRequestStop {
            forceStop()
            return
        }
        stopRequested = true
        print("asking guest to shut down (again to force)")
        do {
            try machine.requestStop()
        } catch {
            forceStop()
            return
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 20) { [self] in forceStop() }
    }

    private func forceStop() {
        guard machine.canStop else { return }
        machine.stop { [self] error in
            if let error { fputs("tpdvm: stop failed: \(error)\n", stderr) }
            finish(error == nil ? 0 : 1)
        }
    }

    private func finish(_ status: Int32) {
        unlink(bundle.controlSocket.path)
        unlink(bundle.inputSocket.path)
        onExit(status)
        exit(status)
    }

    private func serveInputSocket() throws {
        let listener = try UnixSocket.listen(bundle.inputSocket.path)
        Thread.detachNewThread { [self] in
            while true {
                let client = accept(listener, nil, nil)
                if client < 0 {
                    if errno == EINTR || errno == ECONNABORTED { continue }
                    fputs("tpdvm: input socket accept: \(String(cString: strerror(errno)))\n", stderr)
                    return
                }
                Thread.detachNewThread { [self] in serveInput(client) }
            }
        }
    }

    /// One command per line; each reply is written after the event reached the view.
    private func serveInput(_ client: Int32) {
        let input = FileHandle(fileDescriptor: client, closeOnDealloc: true)
        var pending = Data()
        while true {
            let chunk = input.availableData
            if chunk.isEmpty { return }
            pending.append(chunk)
            while let newline = pending.firstIndex(of: UInt8(ascii: "\n")) {
                let line = String(decoding: pending[pending.startIndex ..< newline], as: UTF8.self)
                pending.removeSubrange(pending.startIndex ... newline)
                let reply = DispatchQueue.main.sync { [self] in
                    guard let view else { return "error VM has no window" }
                    return InputCommand.perform(line, on: view)
                }
                input.write(Data((reply + "\n").utf8))
            }
        }
    }

    private func serveControlSocket() throws {
        let listener = try UnixSocket.listen(bundle.controlSocket.path)
        Thread.detachNewThread { [self] in
            while true {
                let client = accept(listener, nil, nil)
                if client < 0 {
                    if errno == EINTR || errno == ECONNABORTED { continue }
                    fputs("tpdvm: control socket accept: \(String(cString: strerror(errno)))\n", stderr)
                    return
                }
                DispatchQueue.main.async { [self] in bridge(client) }
            }
        }
    }

    private func bridge(_ client: Int32) {
        guard let device = machine.socketDevices.first as? VZVirtioSocketDevice, machine.state == .running else {
            reject(client, "VM is not running")
            return
        }
        device.connect(toPort: guestdPort) { [self] result in
            switch result {
            case let .success(connection):
                pump(client, connection.fileDescriptor) {
                    connection.close()
                    close(client)
                }
            case let .failure(error):
                reject(client, "tpd-guestd unreachable on vsock port \(guestdPort) (\(error.localizedDescription)); is it installed in '\(bundle.name)'?")
            }
        }
    }

    private func reject(_ client: Int32, _ message: String) {
        try? FrameChannel(fd: client).send(.error, Array(message.utf8))
        close(client)
    }

    // MARK: VZVirtualMachineDelegate

    func guestDidStop(_: VZVirtualMachine) {
        print("guest stopped")
        finish(0)
    }

    func virtualMachine(_: VZVirtualMachine, didStopWithError error: Error) {
        fputs("tpdvm: VM stopped with error: \(error)\n", stderr)
        finish(1)
    }

    // MARK: NSWindowDelegate

    func windowShouldClose(_: NSWindow) -> Bool {
        stop()
        return false
    }
}
