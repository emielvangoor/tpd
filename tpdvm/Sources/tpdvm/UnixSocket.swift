import Darwin
import Foundation
import TPDWire

enum UnixSocket {
    private static func address(_ path: String) throws -> sockaddr_un {
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        let capacity = MemoryLayout.size(ofValue: address.sun_path)
        guard bytes.count < capacity else { throw HarnessError("socket path longer than \(capacity - 1) bytes: \(path)") }
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: bytes) }
        return address
    }

    private static func withSockaddr<R>(_ address: sockaddr_un, _ body: (UnsafePointer<sockaddr>, socklen_t) -> R) -> R {
        withUnsafeBytes(of: address) {
            body($0.baseAddress!.assumingMemoryBound(to: sockaddr.self), socklen_t(MemoryLayout<sockaddr_un>.size))
        }
    }

    static func listen(_ path: String) throws -> Int32 {
        let address = try address(path)
        unlink(path)
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw HarnessError("socket: \(String(cString: strerror(errno)))") }
        guard withSockaddr(address, { bind(fd, $0, $1) }) == 0, Darwin.listen(fd, 16) == 0 else {
            let message = String(cString: strerror(errno))
            close(fd)
            throw HarnessError("listen on \(path): \(message)")
        }
        return fd
    }

    static func connect(_ path: String) throws -> Int32 {
        let address = try address(path)
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw HarnessError("socket: \(String(cString: strerror(errno)))") }
        guard withSockaddr(address, { Darwin.connect(fd, $0, $1) }) == 0 else {
            let message = String(cString: strerror(errno))
            close(fd)
            throw HarnessError("connect to \(path): \(message)")
        }
        return fd
    }
}

/// Copies bytes both ways between two stream sockets. The first EOF or error in either direction
/// shuts both sockets down (the exec protocol is one request, one reply), then `done` runs once.
func pump(_ a: Int32, _ b: Int32, done: @escaping () -> Void) {
    let group = DispatchGroup()
    for (source, destination) in [(a, b), (b, a)] {
        group.enter()
        Thread.detachNewThread {
            defer { group.leave() }
            var buffer = [UInt8](repeating: 0, count: 64 * 1024)
            while true {
                let n = buffer.withUnsafeMutableBytes { read(source, $0.baseAddress!, $0.count) }
                if n < 0 && errno == EINTR { continue }
                if n <= 0 { break }
                do {
                    try buffer[0 ..< n].withUnsafeBytes { try writeAll(destination, $0) }
                } catch {
                    break
                }
            }
            shutdown(a, SHUT_RDWR)
            shutdown(b, SHUT_RDWR)
        }
    }
    group.notify(queue: .main, execute: done)
}
