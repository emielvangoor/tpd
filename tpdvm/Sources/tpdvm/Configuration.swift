import Foundation
import Virtualization

extension VMBundle {
    /// The full machine: used for installation and for every boot, so the guest always sees the
    /// same hardware.
    func makeConfiguration(console: FileHandle?) throws -> VZVirtualMachineConfiguration {
        let settings = try loadConfig()

        guard let hardwareModel = VZMacHardwareModel(dataRepresentation: try Data(contentsOf: hardwareModel)) else {
            throw HarnessError("\(self.hardwareModel.path) is not a valid hardware model")
        }
        guard hardwareModel.isSupported else {
            throw HarnessError("hardware model of '\(name)' is not supported on this host")
        }
        guard let machineIdentifier = VZMacMachineIdentifier(dataRepresentation: try Data(contentsOf: machineIdentifier)) else {
            throw HarnessError("\(self.machineIdentifier.path) is not a valid machine identifier")
        }
        guard let macAddress = VZMACAddress(string: settings.macAddress) else {
            throw HarnessError("invalid MAC address '\(settings.macAddress)' in \(config.path)")
        }

        let platform = VZMacPlatformConfiguration()
        platform.hardwareModel = hardwareModel
        platform.machineIdentifier = machineIdentifier
        platform.auxiliaryStorage = VZMacAuxiliaryStorage(url: auxiliaryStorage)

        let graphics = VZMacGraphicsDeviceConfiguration()
        graphics.displays = [VZMacGraphicsDisplayConfiguration(widthInPixels: 2560, heightInPixels: 1600, pixelsPerInch: 144)]

        let network = VZVirtioNetworkDeviceConfiguration()
        network.attachment = VZNATNetworkDeviceAttachment()
        network.macAddress = macAddress

        let share = VZVirtioFileSystemDeviceConfiguration(tag: VZVirtioFileSystemDeviceConfiguration.macOSGuestAutomountTag)
        share.share = VZSingleDirectoryShare(directory: VZSharedDirectory(url: Paths.share, readOnly: true))

        let configuration = VZVirtualMachineConfiguration()
        configuration.platform = platform
        configuration.bootLoader = VZMacOSBootLoader()
        configuration.cpuCount = settings.cpuCount
        configuration.memorySize = settings.memorySizeGB * 1024 * 1024 * 1024
        configuration.graphicsDevices = [graphics]
        configuration.storageDevices = [
            VZVirtioBlockDeviceConfiguration(attachment: try VZDiskImageStorageDeviceAttachment(url: disk, readOnly: false)),
        ]
        configuration.networkDevices = [network]
        configuration.keyboards = [VZMacKeyboardConfiguration()]
        configuration.pointingDevices = [VZMacTrackpadConfiguration(), VZUSBScreenCoordinatePointingDeviceConfiguration()]
        configuration.socketDevices = [VZVirtioSocketDeviceConfiguration()]
        configuration.directorySharingDevices = [share]
        if let console {
            let serial = VZVirtioConsoleDeviceSerialPortConfiguration()
            serial.attachment = VZFileHandleSerialPortAttachment(fileHandleForReading: nil, fileHandleForWriting: console)
            configuration.serialPorts = [serial]
        }
        try configuration.validate()
        return configuration
    }
}
