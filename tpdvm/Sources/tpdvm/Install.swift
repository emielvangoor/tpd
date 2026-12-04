import Foundation
import Virtualization

/// Runs the main run loop until `start` calls its completion. Virtualization.framework delivers
/// completions on the main queue.
func waitOnMain<T>(_ start: (@escaping (Result<T, Error>) -> Void) -> Void) throws -> T {
    var outcome: Result<T, Error>?
    start { outcome = $0 }
    while outcome == nil {
        RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.25))
    }
    return try outcome!.get()
}

final class ProgressPrinter {
    private var lastPercent = -1
    private let label: String

    init(_ label: String) { self.label = label }

    func update(_ fraction: Double) {
        let percent = Int(fraction * 100)
        guard percent != lastPercent else { return }
        lastPercent = percent
        print("\r\(label): \(percent)%", terminator: percent == 100 ? "\n" : "")
        fflush(stdout)
    }
}

private final class DownloadDelegate: NSObject, URLSessionDownloadDelegate {
    let destination: URL
    let progress = ProgressPrinter("download")
    var completion: ((Result<URL, Error>) -> Void)?

    init(destination: URL) { self.destination = destination }

    func urlSession(_: URLSession, downloadTask _: URLSessionDownloadTask, didWriteData _: Int64, totalBytesWritten: Int64, totalBytesExpectedToWrite: Int64) {
        guard totalBytesExpectedToWrite > 0 else { return }
        progress.update(Double(totalBytesWritten) / Double(totalBytesExpectedToWrite))
    }

    func urlSession(_: URLSession, downloadTask: URLSessionDownloadTask, didFinishDownloadingTo location: URL) {
        let status = (downloadTask.response as? HTTPURLResponse)?.statusCode ?? 0
        guard status == 200 else {
            complete(.failure(HarnessError("download failed with HTTP \(status)")))
            return
        }
        // The temporary file is deleted when this method returns, so move it now.
        do {
            try FileManager.default.moveItem(at: location, to: destination)
            complete(.success(destination))
        } catch {
            complete(.failure(error))
        }
    }

    func urlSession(_: URLSession, task _: URLSessionTask, didCompleteWithError error: Error?) {
        if let error { complete(.failure(error)) }
    }

    private func complete(_ result: Result<URL, Error>) {
        guard let completion else { return }
        self.completion = nil
        DispatchQueue.main.async { completion(result) }
    }
}

enum Installer {
    /// Downloads the latest restore image this host supports into ~/.tpd/ipsw, once.
    static func fetchLatestIPSW() throws -> URL {
        let image: VZMacOSRestoreImage = try waitOnMain { done in
            VZMacOSRestoreImage.fetchLatestSupported { done($0) }
        }
        let destination = Paths.ipsw.appendingPathComponent(image.url.lastPathComponent)
        if FileManager.default.fileExists(atPath: destination.path) {
            print("already downloaded: \(destination.path)")
            return destination
        }
        try FileManager.default.createDirectory(at: Paths.ipsw, withIntermediateDirectories: true)
        print("macOS \(image.operatingSystemVersion.majorVersion).\(image.operatingSystemVersion.minorVersion) (\(image.buildVersion)) from \(image.url)")
        let delegate = DownloadDelegate(destination: destination)
        let session = URLSession(configuration: .default, delegate: delegate, delegateQueue: nil)
        defer { session.finishTasksAndInvalidate() }
        return try waitOnMain { done in
            delegate.completion = done
            session.downloadTask(with: image.url).resume()
        }
    }

    static func create(_ bundle: VMBundle, ipsw: URL, cpus: Int?, memoryGB: UInt64, diskGB: UInt64) throws {
        guard !bundle.exists else { throw HarnessError("VM '\(bundle.name)' already exists") }
        let image: VZMacOSRestoreImage = try waitOnMain { done in
            VZMacOSRestoreImage.load(from: ipsw) { done($0) }
        }
        guard let requirements = image.mostFeaturefulSupportedConfiguration else {
            throw HarnessError("\(ipsw.lastPathComponent) cannot be installed on this host")
        }
        let cpuCount = max(cpus ?? max(ProcessInfo.processInfo.processorCount / 2, 2), requirements.minimumSupportedCPUCount)
        let minimumMemoryGB = (requirements.minimumSupportedMemorySize + (1 << 30) - 1) >> 30
        let memorySizeGB = max(memoryGB, minimumMemoryGB)

        try FileManager.default.createDirectory(at: bundle.url, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: Paths.share, withIntermediateDirectories: true)
        do {
            let held = try bundle.lock()
            defer { close(held) }
            try requirements.hardwareModel.dataRepresentation.write(to: bundle.hardwareModel)
            try VZMacMachineIdentifier().dataRepresentation.write(to: bundle.machineIdentifier)
            _ = try VZMacAuxiliaryStorage(creatingStorageAt: bundle.auxiliaryStorage, hardwareModel: requirements.hardwareModel, options: [])
            guard FileManager.default.createFile(atPath: bundle.disk.path, contents: nil) else {
                throw HarnessError("cannot create \(bundle.disk.path)")
            }
            let disk = try FileHandle(forWritingTo: bundle.disk)
            try disk.truncate(atOffset: diskGB * 1024 * 1024 * 1024) // sparse
            try disk.close()
            try bundle.saveConfig(VMConfig(
                cpuCount: cpuCount,
                memorySizeGB: memorySizeGB,
                diskSizeGB: diskGB,
                macAddress: VZMACAddress.randomLocallyAdministered().string
            ))

            let machine = VZVirtualMachine(configuration: try bundle.makeConfiguration(console: nil))
            let installer = VZMacOSInstaller(virtualMachine: machine, restoringFromImageAt: ipsw)
            let progress = ProgressPrinter("install")
            let observation = installer.progress.observe(\.fractionCompleted, options: [.new]) { value, _ in
                DispatchQueue.main.async { progress.update(value.fractionCompleted) }
            }
            defer { observation.invalidate() }
            print("installing \(ipsw.lastPathComponent) into '\(bundle.name)': \(cpuCount) CPUs, \(memorySizeGB) GB RAM, \(diskGB) GB disk")
            let _: Void = try waitOnMain { done in installer.install { done($0) } }
        } catch {
            try? FileManager.default.removeItem(at: bundle.url)
            throw error
        }
    }
}
