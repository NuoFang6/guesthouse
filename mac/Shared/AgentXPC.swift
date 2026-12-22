// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
import Foundation
@preconcurrency import Metal

/// What the app asks of the agent over XPC. A message is one line of the agent's JSON, the same
/// words the Unix socket carries (core/src/protocol.rs).
@objc nonisolated protocol AgentService {
    /// Sends one request line; the reply is the answer line.
    func request(_ line: String, reply: @escaping (String) -> Void)
    /// Asks for state-change lines to be sent to `listener` from now on.
    func subscribe(_ listener: AgentListener)
    /// Returns the `MTLSharedEventHandle` registered by `guesthouse-pvg-host` for `service`, if any.
    func frameSyncEvent(forService service: String, reply: @escaping (MTLSharedEventHandle?) -> Void)
}

/// What the agent tells the app without being asked.
@objc nonisolated protocol AgentListener {
    func event(_ line: String)
}

/// Registered by `guesthouse-pvg-host` over `frameSyncMachService` so `Guesthouse.app` can import its
/// `MTLSharedEvent` through the agent without needing direct XPC between helper and UI.
@objc(GuesthouseFrameSyncBroker) nonisolated protocol FrameSyncBroker {
    @objc(registerEvent:forService:reply:)
    func registerEvent(_ handle: MTLSharedEventHandle, forService service: String, reply: @escaping (Bool) -> Void)
    @objc(unregisterEventForService:)
    func unregisterEvent(forService service: String)
}

/// The mach service the launchd form of the agent answers on, as in its plist.
nonisolated let agentMachService = "com.ruxn.guesthouse.agent"
nonisolated let frameSyncMachService = "com.ruxn.guesthouse.framesync"

/// The service's interface for either end of the connection. `subscribe` passes an object, so
/// XPC has to be told that argument is itself a remote object with the listener's interface.
nonisolated func agentServiceInterface() -> NSXPCInterface {
    let interface = NSXPCInterface(with: AgentService.self)
    interface.setInterface(
        NSXPCInterface(with: AgentListener.self),
        for: #selector(AgentService.subscribe(_:)),
        argumentIndex: 0,
        ofReply: false
    )
    interface.setClasses(
        NSSet(array: [MTLSharedEventHandle.self]) as! Set<AnyHashable>,
        for: #selector(AgentService.frameSyncEvent(forService:reply:)),
        argumentIndex: 0,
        ofReply: true
    )
    return interface
}

nonisolated func frameSyncBrokerInterface() -> NSXPCInterface {
    let interface = NSXPCInterface(with: FrameSyncBroker.self)
    interface.setClasses(
        NSSet(array: [MTLSharedEventHandle.self]) as! Set<AnyHashable>,
        for: #selector(FrameSyncBroker.registerEvent(_:forService:reply:)),
        argumentIndex: 0,
        ofReply: false
    )
    return interface
}
