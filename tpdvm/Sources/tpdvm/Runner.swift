import AppKit
import Foundation
import TPDWire
import Virtualization

/// Boots one VM and keeps it running until the guest stops, the window closes or tpdvm gets
/// SIGINT/SIGTERM. While running it serves `control.sock`: each connection is bridged to
/// tpd-guestd on the guest's vsock port.
final class Runner: NSObject, VZVirtualMachineDelegate, NSWindowDelegate {
    private let bundle: VMBundle
    private let recovery: Bool
    private let headless: Bool
    private let onExit: (Int32) -> Void
    private var machine: VZVirtualMachine!
    private var window: NSWindow?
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
        FileManager.default.createFile(atPath: bundle.consoleLog.path, contents: nil)
        let console = try FileHandle(forWritingTo: bundle.consoleLog)
        machine = VZVirtualMachine(configuration: try bundle.makeConfiguration(console: console))
        machine.delegate = self

        let app = NSApplication.shared
        app.setActivationPolicy(headless ? .prohibited : .regular)
        if !headless { openWindow() }
        installSignalHandlers()
        try serveControlSocket()

        let options = VZMacOSVirtualMachineStartOptions()
        options.startUpFromMacOSRecovery = recovery
        machine.start(options: options) { [self] error in
            if let error {
                fputs("tpdvm: start failed: \(error)\n", stderr)
                finish(1)
            }
            print("'\(bundle.name)' running\(recovery ? " in recovery" : ""); console: \(bundle.consoleLog.path)")
        }
        app.run()
        fatalError("NSApplication.run returned")
    }

    private func openWindow() {
        let view = VZVirtualMachineView()
        view.virtualMachine = machine
        view.capturesSystemKeys = true
        view.automaticallyReconfiguresDisplay = true
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1280, height: 800),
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
        onExit(status)
        exit(status)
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
