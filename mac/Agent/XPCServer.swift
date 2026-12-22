// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
import Foundation
import GuesthouseCore
@preconcurrency import Metal

/// The agent core's handle, which the core allows to be used from any thread.
struct AgentHandle: @unchecked Sendable {
    let raw: OpaquePointer
}

/// How long with nothing running and nobody connected before the agent leaves. launchd starts
/// it again when the app next asks.
private let idleLimit = 10

/// Stores `MTLSharedEventHandle` objects registered by active `guesthouse-pvg-host` publishers
/// keyed by rmframes bootstrap service name, cleaning up automatically when a publisher exits.
final class FrameSyncRegistry: @unchecked Sendable {
    private let lock = NSLock()
    private var entries: [String: (connectionID: UUID, handle: MTLSharedEventHandle)] = [:]

    func register(_ handle: MTLSharedEventHandle, forService service: String, connectionID: UUID) {
        lock.lock()
        entries[service] = (connectionID, handle)
        lock.unlock()
    }

    func unregister(service: String, connectionID: UUID) {
        lock.lock()
        if entries[service]?.connectionID == connectionID {
            entries.removeValue(forKey: service)
        }
        lock.unlock()
    }

    func removeAll(for connectionID: UUID) {
        lock.lock()
        entries = entries.filter { $0.value.connectionID != connectionID }
        lock.unlock()
    }

    func handle(forService service: String) -> MTLSharedEventHandle? {
        lock.lock()
        let found = entries[service]?.handle
        lock.unlock()
        return found
    }
}

/// Answers on the mach service `agentMachService` and brokers `frameSyncMachService`; never returns.
func serveXPC(agent: OpaquePointer) -> Never {
    let handle = AgentHandle(raw: agent)
    let syncRegistry = FrameSyncRegistry()

    let server = XPCServer(agent: handle, syncRegistry: syncRegistry)
    let listener = NSXPCListener(machServiceName: agentMachService)
    listener.delegate = server
    // Only our own app or standalone screen viewer may talk to the agent, signed by the agent's own team.
    listener.setConnectionCodeSigningRequirement(
        peersRequirement(identifiers: ["com.ruxn.guesthouse", "com.ruxn.guesthouse.screen"])
    )
    listener.resume()

    let syncServer = FrameSyncServer(registry: syncRegistry)
    let syncListener = NSXPCListener(machServiceName: frameSyncMachService)
    syncListener.delegate = syncServer
    if let teamReq = teamPeerRequirement() {
        syncListener.setConnectionCodeSigningRequirement(teamReq)
    }
    syncListener.resume()

    Thread.detachNewThread {
        var idleSeconds = 0
        while true {
            sleep(1)
            idleSeconds = guesthouse_agent_is_idle(handle.raw) ? idleSeconds + 1 : 0
            if idleSeconds >= idleLimit {
                fputs("guesthouse-agent: idle, leaving\n", stderr)
                exit(0)
            }
        }
    }
    withExtendedLifetime((server, listener, syncServer, syncListener)) {
        RunLoop.main.run()
    }
    exit(0)
}

final class XPCServer: NSObject, NSXPCListenerDelegate {
    let agent: AgentHandle
    let syncRegistry: FrameSyncRegistry

    init(agent: AgentHandle, syncRegistry: FrameSyncRegistry) {
        self.agent = agent
        self.syncRegistry = syncRegistry
    }

    func listener(_ listener: NSXPCListener, shouldAcceptNewConnection connection: NSXPCConnection) -> Bool {
        let service = XPCService(agent: agent, syncRegistry: syncRegistry, connection: connection)
        connection.exportedInterface = agentServiceInterface()
        connection.remoteObjectInterface = NSXPCInterface(with: AgentListener.self)
        connection.exportedObject = service
        connection.invalidationHandler = { service.stopListening() }
        connection.resume()
        return true
    }
}

/// One app connection.
final class XPCService: NSObject, AgentService, @unchecked Sendable {
    private let agent: AgentHandle
    private let syncRegistry: FrameSyncRegistry
    private let connection: NSXPCConnection
    private let lock = NSLock()
    private var listening = true

    init(agent: AgentHandle, syncRegistry: FrameSyncRegistry, connection: NSXPCConnection) {
        self.agent = agent
        self.syncRegistry = syncRegistry
        self.connection = connection
    }

    func request(_ line: String, reply: @escaping (String) -> Void) {
        guard let answer = guesthouse_agent_handle(agent.raw, line) else {
            reply(#"{"v":1,"id":0,"ok":false,"error":"the agent gave no answer"}"#)
            return
        }
        reply(String(cString: answer))
        guesthouse_string_free(answer)
    }

    func subscribe(_ listener: AgentListener) {
        guard let events = guesthouse_agent_events(agent.raw) else { return }
        let box = EventsBox(raw: events)
        nonisolated(unsafe) let listener = listener
        Thread.detachNewThread { [self] in
            while isListening {
                guard let line = guesthouse_events_next(box.raw, 1000) else { continue }
                listener.event(String(cString: line))
                guesthouse_string_free(line)
            }
            guesthouse_events_close(box.raw)
        }
    }

    func frameSyncEvent(forService service: String, reply: @escaping (MTLSharedEventHandle?) -> Void) {
        reply(syncRegistry.handle(forService: service))
    }

    func stopListening() {
        lock.lock()
        listening = false
        lock.unlock()
    }

    private var isListening: Bool {
        lock.lock()
        defer { lock.unlock() }
        return listening
    }
}

final class FrameSyncServer: NSObject, NSXPCListenerDelegate {
    private let registry: FrameSyncRegistry

    init(registry: FrameSyncRegistry) {
        self.registry = registry
    }

    func listener(_ listener: NSXPCListener, shouldAcceptNewConnection connection: NSXPCConnection) -> Bool {
        let connectionID = UUID()
        let handler = FrameSyncConnection(registry: registry, connectionID: connectionID)
        connection.exportedInterface = frameSyncBrokerInterface()
        connection.exportedObject = handler
        connection.invalidationHandler = { [registry] in
            registry.removeAll(for: connectionID)
        }
        connection.resume()
        return true
    }
}

private final class FrameSyncConnection: NSObject, FrameSyncBroker, @unchecked Sendable {
    private let registry: FrameSyncRegistry
    private let connectionID: UUID

    init(registry: FrameSyncRegistry, connectionID: UUID) {
        self.registry = registry
        self.connectionID = connectionID
    }

    func registerEvent(_ handle: MTLSharedEventHandle, forService service: String, reply: @escaping (Bool) -> Void) {
        registry.register(handle, forService: service, connectionID: connectionID)
        reply(true)
    }

    func unregisterEvent(forService service: String) {
        registry.unregister(service: service, connectionID: connectionID)
    }
}

private struct EventsBox: @unchecked Sendable {
    let raw: OpaquePointer
}
