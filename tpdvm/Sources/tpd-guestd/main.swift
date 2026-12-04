import Darwin
import Foundation
import TPDWire

// Guest agent: accepts vsock connections from the host on `guestdPort` and runs one command
// per connection. Installed as a root LaunchDaemon by guest/install-guestd.sh.

func fail(_ op: String) -> Never {
    FileHandle.standardError.write(Data("tpd-guestd: \(op): \(String(cString: strerror(errno)))\n".utf8))
    exit(1)
}

// launchd points stdout at /var/log/tpd-guestd.log; line-buffer it so lines appear immediately.
setvbuf(stdout, nil, _IOLBF, 0)

let listener = socket(AF_VSOCK, SOCK_STREAM, 0)
if listener < 0 { fail("socket(AF_VSOCK)") }

// struct sockaddr_vm from <sys/vsock.h>: len, family, reserved, port, cid (packed, 12 bytes).
var address = [UInt8](repeating: 0, count: 12)
address[0] = 12
address[1] = UInt8(AF_VSOCK)
withUnsafeBytes(of: guestdPort) { address.replaceSubrange(4 ..< 8, with: $0) }
withUnsafeBytes(of: UInt32.max) { address.replaceSubrange(8 ..< 12, with: $0) } // VMADDR_CID_ANY
let bound = address.withUnsafeBytes {
    bind(listener, $0.baseAddress!.assumingMemoryBound(to: sockaddr.self), socklen_t($0.count))
}
if bound < 0 { fail("bind(vsock port \(guestdPort))") }
if listen(listener, 16) < 0 { fail("listen") }
print("tpd-guestd: listening on vsock port \(guestdPort)")

while true {
    let client = accept(listener, nil, nil)
    if client < 0 {
        if errno == EINTR || errno == ECONNABORTED { continue }
        fail("accept")
    }
    Thread.detachNewThread {
        ExecServer.serve(FrameChannel(fd: client))
        close(client)
    }
}
