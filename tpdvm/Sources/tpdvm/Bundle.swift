import Darwin
import Foundation
import Virtualization

enum Paths {
    static let root = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".tpd")
    static let vms = root.appendingPathComponent("vms")
    static let ipsw = root.appendingPathComponent("ipsw")
    /// Shared read-only into every guest; mounted under /Volumes/My Shared Files.
    static let share = root.appendingPathComponent("share")
}

struct VMConfig: Codable {
    var cpuCount: Int
    var memorySizeGB: UInt64
    var diskSizeGB: UInt64
    var macAddress: String
}

struct HarnessError: Error, CustomStringConvertible {
    let description: String
    init(_ description: String) { self.description = description }
}

/// A VM on disk: `~/.tpd/vms/<name>/`.
struct VMBundle {
    let name: String
    let url: URL

    init(name: String) throws {
        guard !name.isEmpty, !name.contains("/"), !name.hasPrefix(".") else {
            throw HarnessError("invalid VM name '\(name)'")
        }
        self.name = name
        url = Paths.vms.appendingPathComponent(name)
    }

    var config: URL { url.appendingPathComponent("config.json") }
    var hardwareModel: URL { url.appendingPathComponent("hardware-model.bin") }
    var machineIdentifier: URL { url.appendingPathComponent("machine-id.bin") }
    var auxiliaryStorage: URL { url.appendingPathComponent("aux.img") }
    var disk: URL { url.appendingPathComponent("disk.img") }
    var controlSocket: URL { url.appendingPathComponent("control.sock") }
    var inputSocket: URL { url.appendingPathComponent("input.sock") }
    var lockFile: URL { url.appendingPathComponent(".lock") }

    /// The files that make up a VM; a clone copies exactly this set.
    var imageFiles: [URL] { [config, hardwareModel, machineIdentifier, auxiliaryStorage, disk] }

    var exists: Bool { FileManager.default.fileExists(atPath: config.path) }

    func requireExisting() throws {
        guard exists else { throw HarnessError("no VM named '\(name)' in \(Paths.vms.path)") }
    }

    func loadConfig() throws -> VMConfig {
        try JSONDecoder().decode(VMConfig.self, from: Data(contentsOf: config))
    }

    func saveConfig(_ value: VMConfig) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        try encoder.encode(value).write(to: config, options: .atomic)
    }

    /// Takes the per-VM lock for the lifetime of the process. Throws when another tpdvm runs it.
    func lock() throws -> Int32 {
        let fd = open(lockFile.path, O_CREAT | O_RDWR | O_CLOEXEC, 0o644)
        guard fd >= 0 else { throw HarnessError("open \(lockFile.path): \(String(cString: strerror(errno)))") }
        guard flock(fd, LOCK_EX | LOCK_NB) == 0 else {
            close(fd)
            throw HarnessError("VM '\(name)' is already running")
        }
        return fd
    }

    var isRunning: Bool {
        guard let fd = try? lock() else { return exists }
        close(fd)
        return false
    }

    static func all() throws -> [VMBundle] {
        guard FileManager.default.fileExists(atPath: Paths.vms.path) else { return [] }
        return try FileManager.default.contentsOfDirectory(atPath: Paths.vms.path)
            .sorted()
            .compactMap { try? VMBundle(name: $0) }
            .filter(\.exists)
    }

    /// Copy-on-write clone with a fresh machine identifier and MAC address, so the clone can run
    /// next to its source.
    func clone(to destination: VMBundle) throws {
        try requireExisting()
        guard !destination.exists else { throw HarnessError("VM '\(destination.name)' already exists") }
        let held = try lock()
        defer { close(held) }
        try FileManager.default.createDirectory(at: destination.url, withIntermediateDirectories: true)
        do {
            for (source, target) in zip(imageFiles, destination.imageFiles) {
                guard clonefile(source.path, target.path, 0) == 0 else {
                    throw HarnessError("clonefile \(source.lastPathComponent): \(String(cString: strerror(errno)))")
                }
            }
            try VZMacMachineIdentifier().dataRepresentation.write(to: destination.machineIdentifier)
            var config = try loadConfig()
            config.macAddress = VZMACAddress.randomLocallyAdministered().string
            try destination.saveConfig(config)
        } catch {
            try? FileManager.default.removeItem(at: destination.url)
            throw error
        }
    }

    func remove() throws {
        try requireExisting()
        let held = try lock()
        defer { close(held) }
        try FileManager.default.removeItem(at: url)
    }
}
