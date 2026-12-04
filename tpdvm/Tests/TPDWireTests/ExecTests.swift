import CryptoKit
import Darwin
import Foundation
import Testing
@testable import TPDWire

/// Runs a request through ExecServer and ExecClient over a socketpair, as tpdvm and tpd-guestd do
/// over vsock, and captures the client's output in pipes.
private func roundTrip(_ argv: [String]) throws -> (status: Int32, stdout: [UInt8], stderr: [UInt8]) {
    var pair: [Int32] = [0, 0]
    #expect(socketpair(AF_UNIX, SOCK_STREAM, 0, &pair) == 0)
    defer { close(pair[0]); close(pair[1]) }

    let server = Thread { ExecServer.serve(FrameChannel(fd: pair[1])) }
    server.start()

    let out = Pipe()
    let err = Pipe()
    var stdout: [UInt8] = []
    var stderr: [UInt8] = []
    let drained = DispatchGroup()
    for (pipe, sink) in [(out, 0), (err, 1)] {
        drained.enter()
        Thread.detachNewThread {
            let data = pipe.fileHandleForReading.readDataToEndOfFile()
            if sink == 0 { stdout = Array(data) } else { stderr = Array(data) }
            drained.leave()
        }
    }
    let status = try ExecClient.run(
        ExecRequest(argv: argv),
        over: FrameChannel(fd: pair[0]),
        stdout: out.fileHandleForWriting.fileDescriptor,
        stderr: err.fileHandleForWriting.fileDescriptor
    )
    try out.fileHandleForWriting.close()
    try err.fileHandleForWriting.close()
    drained.wait()
    return (status, stdout, stderr)
}

@Test func separatesStdoutAndStderr() throws {
    let result = try roundTrip(["sh", "-c", "echo out; echo err >&2"])
    #expect(result.status == 0)
    #expect(String(decoding: result.stdout, as: UTF8.self) == "out\n")
    #expect(String(decoding: result.stderr, as: UTF8.self) == "err\n")
}

@Test func propagatesExitStatus() throws {
    #expect(try roundTrip(["sh", "-c", "exit 3"]).status == 3)
}

@Test func reportsSignalAs128PlusSignal() throws {
    #expect(try roundTrip(["sh", "-c", "kill -TERM $$"]).status == 128 + SIGTERM)
}

/// Larger than the ~5 MiB where a macOS 26 guest drops non-blocking vsock writes, and not a
/// multiple of the frame size, so chunking and reassembly are exercised.
@Test func streamsLargeOutputIntact() throws {
    let size = 12 * 1024 * 1024 + 123
    // Random bytes go to stderr; their digest, computed in the guest-side process, to stdout.
    let result = try roundTrip(["sh", "-c", "head -c \(size) /dev/urandom | tee /dev/stderr | shasum -a 256"])
    #expect(result.status == 0)
    #expect(result.stderr.count == size)
    let digest = SHA256.hash(data: result.stderr).map { String(format: "%02x", $0) }.joined()
    #expect(String(decoding: result.stdout.prefix(64), as: UTF8.self) == digest)
}

@Test func unknownCommandFailsWithEnvStatus() throws {
    let result = try roundTrip(["tpd-no-such-command"])
    #expect(result.status == 127)
}

@Test func rejectsOversizedFrameHeader() throws {
    var pair: [Int32] = [0, 0]
    #expect(socketpair(AF_UNIX, SOCK_STREAM, 0, &pair) == 0)
    defer { close(pair[0]); close(pair[1]) }
    let header: [UInt8] = [0xFF, 0xFF, 0xFF, 0xFF, FrameType.stdout.rawValue]
    try header.withUnsafeBytes { try writeAll(pair[1], $0) }
    #expect(throws: WireError.self) { try FrameChannel(fd: pair[0]).receive() }
}

@Test func truncatedFrameIsAnError() throws {
    var pair: [Int32] = [0, 0]
    #expect(socketpair(AF_UNIX, SOCK_STREAM, 0, &pair) == 0)
    defer { close(pair[0]) }
    let partial: [UInt8] = [0, 0, 0, 10, FrameType.stdout.rawValue, 1, 2]
    try partial.withUnsafeBytes { try writeAll(pair[1], $0) }
    close(pair[1])
    #expect(throws: WireError.self) { try FrameChannel(fd: pair[0]).receive() }
}
