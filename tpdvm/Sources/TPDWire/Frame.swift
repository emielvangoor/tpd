import Foundation

/// vsock port tpd-guestd listens on inside the guest.
public let guestdPort: UInt32 = 1024

/// Largest payload of a single frame. Output streams are split into frames of at most this size,
/// and every write is blocking: a macOS 26 guest loses data on large non-blocking vsock writes.
public let maxFramePayload = 64 * 1024

public enum FrameType: UInt8, Sendable {
    case execRequest = 1
    case stdout = 2
    case stderr = 3
    case exit = 4
    case error = 5
}

public struct Frame: Equatable, Sendable {
    public let type: FrameType
    public let payload: [UInt8]

    public init(type: FrameType, payload: [UInt8]) {
        self.type = type
        self.payload = payload
    }
}

public enum WireError: Error, CustomStringConvertible {
    case io(String, Int32)
    case truncated
    case badFrame(String)
    case remote(String)
    case closed

    public var description: String {
        switch self {
        case let .io(op, errno): "\(op): \(String(cString: strerror(errno)))"
        case .truncated: "connection closed in the middle of a frame"
        case let .badFrame(reason): "bad frame: \(reason)"
        case let .remote(message): message
        case .closed: "connection closed before the command finished"
        }
    }
}

/// Writes all bytes to a blocking file descriptor.
public func writeAll(_ fd: Int32, _ buffer: UnsafeRawBufferPointer) throws {
    var offset = 0
    while offset < buffer.count {
        let n = write(fd, buffer.baseAddress! + offset, buffer.count - offset)
        if n < 0 {
            if errno == EINTR { continue }
            throw WireError.io("write", errno)
        }
        offset += n
    }
}

/// Frame I/O over a blocking stream socket: a 4-byte big-endian payload length, a 1-byte type,
/// then the payload. Sends are serialized so several threads may share one channel.
public final class FrameChannel: @unchecked Sendable {
    public let fd: Int32
    private let sendLock = NSLock()

    public init(fd: Int32) {
        self.fd = fd
    }

    /// Sends `payload`. Output types (`stdout`, `stderr`) are split into frames of at most
    /// `maxFramePayload` bytes; every other type must fit in one frame.
    public func send(_ type: FrameType, _ payload: [UInt8]) throws {
        switch type {
        case .stdout, .stderr:
            var start = 0
            repeat {
                let end = min(start + maxFramePayload, payload.count)
                try sendFrame(type, payload[start ..< end])
                start = end
            } while start < payload.count
        case .execRequest, .exit, .error:
            guard payload.count <= maxFramePayload else {
                throw WireError.badFrame("\(type) payload of \(payload.count) bytes exceeds \(maxFramePayload)")
            }
            try sendFrame(type, payload[...])
        }
    }

    private func sendFrame(_ type: FrameType, _ payload: ArraySlice<UInt8>) throws {
        var header = [UInt8](repeating: 0, count: 5)
        let length = UInt32(payload.count)
        header[0] = UInt8(length >> 24)
        header[1] = UInt8((length >> 16) & 0xFF)
        header[2] = UInt8((length >> 8) & 0xFF)
        header[3] = UInt8(length & 0xFF)
        header[4] = type.rawValue
        sendLock.lock()
        defer { sendLock.unlock() }
        try header.withUnsafeBytes { try writeAll(fd, $0) }
        try payload.withUnsafeBytes { try writeAll(fd, $0) }
    }

    /// Returns the next frame, or nil when the peer closed the connection between frames.
    public func receive() throws -> Frame? {
        var header = [UInt8](repeating: 0, count: 5)
        guard try readExactly(&header, allowEOF: true) else { return nil }
        let length = Int(header[0]) << 24 | Int(header[1]) << 16 | Int(header[2]) << 8 | Int(header[3])
        guard length <= maxFramePayload else {
            throw WireError.badFrame("payload length \(length) exceeds \(maxFramePayload)")
        }
        guard let type = FrameType(rawValue: header[4]) else {
            throw WireError.badFrame("unknown frame type \(header[4])")
        }
        var payload = [UInt8](repeating: 0, count: length)
        _ = try readExactly(&payload, allowEOF: false)
        return Frame(type: type, payload: payload)
    }

    /// Fills `buffer`. Returns false only when `allowEOF` and the peer closed before the first byte.
    private func readExactly(_ buffer: inout [UInt8], allowEOF: Bool) throws -> Bool {
        var offset = 0
        while offset < buffer.count {
            let n = buffer.withUnsafeMutableBytes { read(fd, $0.baseAddress! + offset, $0.count - offset) }
            if n < 0 {
                if errno == EINTR { continue }
                throw WireError.io("read", errno)
            }
            if n == 0 {
                if offset == 0 && allowEOF { return false }
                throw WireError.truncated
            }
            offset += n
        }
        return true
    }
}
