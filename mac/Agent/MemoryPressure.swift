// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
import Darwin
import Foundation
import GuesthouseCore

/// Subscribes to macOS memory-pressure notifications on a dedicated serial queue and forwards
/// warning/critical transitions to the Rust agent core without blocking the dispatch queue.
///
/// `DispatchSourceMemoryPressure` is edge-triggered: when macOS starts in or remains continuously
/// at warning/critical pressure (`kern.memorystatus_vm_pressure_level >= 2`), XNU does not re-emit
/// events while clean Linux pagecache keeps growing. A lightweight 30 s timer polls the kernel
/// pressure level and forwards a non-blocking `warn` trim (`drop_caches=1`, never `compact_memory`)
/// while pressure stays elevated.
final class MemoryPressure: @unchecked Sendable {
    private static let pollInterval: DispatchTimeInterval = .seconds(30)
    private static let pollLeeway: DispatchTimeInterval = .seconds(5)
    // XNU kern.memorystatus_vm_pressure_level: 1 = normal, 2 = warning, 4 = critical.
    private static let pressureWarnLevel: Int32 = 2

    private let agent: OpaquePointer
    private let queue = DispatchQueue(label: "com.ruxn.guesthouse.agent.memory-pressure")
    private let source: DispatchSourceMemoryPressure
    private let timer: DispatchSourceTimer
    nonisolated(unsafe) private static var active: MemoryPressure?

    private init(_ agent: OpaquePointer) {
        self.agent = agent
        self.source = DispatchSource.makeMemoryPressureSource(eventMask: [.warning, .critical], queue: queue)
        self.timer = DispatchSource.makeTimerSource(queue: queue)
    }

    private static func currentPressureLevel() -> Int32 {
        var level: Int32 = 0
        var size = MemoryLayout<Int32>.size
        guard sysctlbyname("kern.memorystatus_vm_pressure_level", &level, &size, nil, 0) == 0 else {
            return 0
        }
        return level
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
        listener.timer.schedule(
            deadline: .now() + pollInterval,
            repeating: pollInterval,
            leeway: pollLeeway
        )
        listener.timer.setEventHandler { [weak listener] in
            guard let listener else { return }
            if Self.currentPressureLevel() >= Self.pressureWarnLevel {
                // Sustained pressure polling always forwards WARNING (`drop_caches=1`, never
                // synchronous `compact_memory`) so active workloads see no stall.
                guesthouse_agent_memory_pressure(listener.agent, GUESTHOUSE_MEMORY_PRESSURE_WARNING)
            }
        }
        listener.source.resume()
        listener.timer.resume()
        // Keep the sources alive until process exit, matching SystemPower.
        active = listener
    }
}
