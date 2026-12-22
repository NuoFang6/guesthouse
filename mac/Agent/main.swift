// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
import Foundation
import GuesthouseCore

// guesthouse-agent: owns the running machines so the app is UI only. The machines, their
// processes and every message live in the Rust core; this file only chooses how the app reaches
// it.
//
//   --xpc           answer on the mach service (what launchd starts it with)
//   --socket [PATH] answer on a Unix socket, by default agent.sock in the support folder (what
//                   the app starts when launchd's way is not available); a Developer ID-signed
//                   agent answers on the mach service only and refuses it
//   --print-state   print every machine's state as one line of JSON and leave

setvbuf(stdout, nil, _IOLBF, 0)
setvbuf(stderr, nil, _IOLBF, 0)

let arguments = CommandLine.arguments
let bundleInfo = Bundle.main.infoDictionary
let version = bundleInfo?["CFBundleShortVersionString"] as? String ?? "0"
let build = bundleInfo?["CFBundleVersion"] as? String ?? "0"
// launchd gives the agent no output of its own: from the start, what it says about the machines
// (adopting them included) goes to Run/agent.log, which the log window and a problem report read.
if arguments.contains("--xpc"), !guesthouse_agent_log_to_file("\(version) (\(build))") {
    fputs("guesthouse-agent: its log could not be opened\n", stderr)
}

let signed = isSignedBuild()
guard let agent = guesthouse_agent_new(signed) else {
    fputs("guesthouse-agent: no home folder\n", stderr)
    exit(1)
}
// Which build this is, so the app can tell its own agent from one an older app left running.
guesthouse_agent_set_build(agent, version, build)

if arguments.contains("--print-state") {
    if let answer = guesthouse_agent_handle(agent, #"{"v":1,"id":1,"op":"list"}"#) {
        print(String(cString: answer))
        guesthouse_string_free(answer)
    }
    exit(0)
}

SystemPower.listen(agent)
MemoryPressure.listen(agent)

if arguments.contains("--xpc") {
    serveXPC(agent: agent)
}
if signed {
    fputs("guesthouse-agent: a signed agent answers over XPC only (--xpc)\n", stderr)
    exit(1)
}

var socketPath = ""
if let index = arguments.firstIndex(of: "--socket"), index + 1 < arguments.count, !arguments[index + 1].hasPrefix("--") {
    socketPath = arguments[index + 1]
} else if let path = guesthouse_agent_socket_path() {
    socketPath = String(cString: path)
    guesthouse_string_free(path)
}
guard !socketPath.isEmpty else {
    fputs("guesthouse-agent: no socket path\n", stderr)
    exit(1)
}
switch guesthouse_agent_serve(agent, socketPath) {
case 0:
    fputs("guesthouse-agent: idle, leaving\n", stderr)
    exit(0)
case 1:
    fputs("guesthouse-agent: another agent has \(socketPath)\n", stderr)
    exit(0)
default:
    exit(1)
}
