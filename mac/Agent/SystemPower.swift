// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
import Foundation
import GuesthouseCore
import IOKit.pwr_mgt

/// The socket server blocks in Rust. Deliver notifications on a serial queue of our own,
/// in the same order for both servers, even when nobody runs the main run loop.
final class SystemPower {
    private let agent: OpaquePointer
    private var root: io_connect_t = 0
    private var port: IONotificationPortRef?
    private var notifier: io_object_t = 0
    private let queue = DispatchQueue(label: "com.ruxn.guesthouse.agent.power")

    private init(_ agent: OpaquePointer) {
        self.agent = agent
    }

    static func listen(_ agent: OpaquePointer) {
        // Like the agent itself, the callback context and registration live until process exit.
        let listener = SystemPower(agent)
        let context = Unmanaged.passRetained(listener)
        listener.root = IORegisterForSystemPower(context.toOpaque(), &listener.port, { raw, _, message, argument in
            guard let raw else { return }
            let listener = Unmanaged<SystemPower>.fromOpaque(raw).takeUnretainedValue()
            guesthouse_agent_power(listener.agent, message, listener.root, Int(bitPattern: argument))
        }, &listener.notifier)
        guard listener.root != 0, let port = listener.port else {
            context.release()
            fputs("guesthouse-agent: no system power notifications, checking the clocks only\n", stderr)
            return
        }
        IONotificationPortSetDispatchQueue(port, listener.queue)
    }
}
