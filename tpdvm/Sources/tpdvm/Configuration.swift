import Foundation
import Virtualization

extension VMBundle {
    /// The full machine: used for installation and for every boot, so the guest always sees the
    /// same hardware.
    func makeConfiguration() throws -> VZVirtualMachineConfiguration {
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

        // Guest audio plays on the host: macOS audio is testable without WindowServer and
        // audiomxd (takeover.sh).
        let output = VZVirtioSoundDeviceOutputStreamConfiguration()
        output.sink = VZHostAudioOutputStreamSink()
        let sound = VZVirtioSoundDeviceConfiguration()
        sound.streams = [output]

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
        configuration.audioDevices = [sound]
        // USB devices are plain IOHID devices in the guest, readable without WindowServer. The
        // Mac keyboard/trackpad go through AppleVirtualPlatformHIDBridge into the HID event system
        // that WindowServer hosts, and the bridge busy-loops without it (docs/probes/p3).
        configuration.keyboards = [VZUSBKeyboardConfiguration()]
        configuration.pointingDevices = [VZUSBScreenCoordinatePointingDeviceConfiguration()]
        configuration.socketDevices = [VZVirtioSocketDeviceConfiguration()]
        configuration.directorySharingDevices = [share]
        try configuration.validate()
        return configuration
    }
}
