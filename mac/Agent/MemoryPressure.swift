// SPDX-License-Identifier: GPL-2.0-or-later
import Foundation
import GuesthouseCore

/// Subscribes to macOS memory-pressure notifications on a dedicated serial queue and forwards
/// warning/critical transitions to the Rust agent core without blocking the dispatch queue.
final class MemoryPressure: @unchecked Sendable {
    private let agent: OpaquePointer
    private let queue = DispatchQueue(label: "com.ruxn.guesthouse.agent.memory-pressure")
    private let source: DispatchSourceMemoryPressure
    nonisolated(unsafe) private static var active: MemoryPressure?

    private init(_ agent: OpaquePointer) {
        self.agent = agent
        self.source = DispatchSource.makeMemoryPressureSource(eventMask: [.warning, .critical], queue: queue)
    }

    static func listen(_ agent: OpaquePointer) {
        let listener = MemoryPressure(agent)
        listener.source.setEventHandler { [weak listener] in
            guard let listener else { return }
            let event = listener.source.data
            if event.contains(.critical) {
                guesthouse_agent_memory_pressure(listener.agent, GUESTHOUSE_MEMORY_PRESSURE_CRITICAL)
            } else if event.contains(.warning) {
                guesthouse_agent_memory_pressure(listener.agent, GUESTHOUSE_MEMORY_PRESSURE_WARNING)
            }
        }
        listener.source.resume()
        // Keep the source alive until process exit, matching SystemPower.
        active = listener
    }
}
