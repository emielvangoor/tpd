import Foundation

/// A command for tpd-guestd to run. `argv[0]` is resolved through PATH (`/usr/bin/env`).
public struct ExecRequest: Codable, Equatable, Sendable {
    public let argv: [String]

    public init(argv: [String]) {
        self.argv = argv
    }
}

/// Guest side: reads one `execRequest`, runs it with stdin on /dev/null, streams stdout and
/// stderr back as frames and finishes with an `exit` frame (or an `error` frame).
public enum ExecServer {
    public static func serve(_ channel: FrameChannel) {
        do {
            guard let frame = try channel.receive() else { return }
            guard frame.type == .execRequest else {
                throw WireError.badFrame("expected execRequest, got \(frame.type)")
            }
            let request = try JSONDecoder().decode(ExecRequest.self, from: Data(frame.payload))
            guard !request.argv.isEmpty else { throw WireError.badFrame("empty argv") }
            let status = try run(request, channel)
            try channel.send(.exit, withUnsafeBytes(of: status.bigEndian) { Array($0) })
        } catch {
            try? channel.send(.error, Array("\(error)".utf8))
        }
    }

    private static func run(_ request: ExecRequest, _ channel: FrameChannel) throws -> Int32 {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        process.arguments = request.argv
        process.standardInput = FileHandle.nullDevice
        let stdout = Pipe()
        let stderr = Pipe()
        process.standardOutput = stdout
        process.standardError = stderr
        try process.run()

        let readers = DispatchGroup()
        for (pipe, type) in [(stdout, FrameType.stdout), (stderr, FrameType.stderr)] {
            readers.enter()
            Thread.detachNewThread {
                defer { readers.leave() }
                forward(pipe.fileHandleForReading.fileDescriptor, as: type, to: channel, process: process)
            }
        }
        readers.wait()
        process.waitUntilExit()
        switch process.terminationReason {
        case .exit: return process.terminationStatus
        case .uncaughtSignal: return 128 + process.terminationStatus
        @unknown default: return 255
        }
    }

    /// Copies a pipe to the channel until EOF. When the client is gone the process is terminated
    /// and the pipe still drained, so the child never blocks on a full pipe.
    private static func forward(_ fd: Int32, as type: FrameType, to channel: FrameChannel, process: Process) {
        var buffer = [UInt8](repeating: 0, count: maxFramePayload)
        var clientGone = false
        while true {
            let n = buffer.withUnsafeMutableBytes { read(fd, $0.baseAddress!, $0.count) }
            if n < 0 && errno == EINTR { continue }
            if n <= 0 { return }
            if clientGone { continue }
            do {
                try channel.send(type, Array(buffer[0 ..< n]))
            } catch {
                clientGone = true
                process.terminate()
            }
        }
    }
}

/// Host side: sends one request and streams the reply to local file descriptors.
public enum ExecClient {
    /// Returns the remote exit status (128 + signal for a signalled process).
    public static func run(_ request: ExecRequest, over channel: FrameChannel, stdout: Int32, stderr: Int32) throws -> Int32 {
        try channel.send(.execRequest, Array(try JSONEncoder().encode(request)))
        while let frame = try channel.receive() {
            switch frame.type {
            case .stdout: try frame.payload.withUnsafeBytes { try writeAll(stdout, $0) }
            case .stderr: try frame.payload.withUnsafeBytes { try writeAll(stderr, $0) }
            case .exit:
                guard frame.payload.count == 4 else { throw WireError.badFrame("exit payload of \(frame.payload.count) bytes") }
                return frame.payload.withUnsafeBytes { Int32(bigEndian: $0.loadUnaligned(as: Int32.self)) }
            case .error: throw WireError.remote(String(decoding: frame.payload, as: UTF8.self))
            case .execRequest: throw WireError.badFrame("unexpected execRequest from guest")
            }
        }
        throw WireError.closed
    }
}
