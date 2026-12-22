// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
import Foundation
import Security

/// The code-signing requirement the app and the agent hold each other to: the other's identifier,
/// and, when this program is signed by a team, a certificate Apple issued to that same team. An
/// ad hoc build has no team, and its peer is then held to the identifier.
nonisolated func peerRequirement(identifier: String) -> String {
    codeRequirement(identifier: identifier, team: signingTeam())
}

/// Code-signing requirement matching any peer whose bundle identifier is in `identifiers`, signed
/// by the same Apple team when this binary has one.
nonisolated func peersRequirement(identifiers: [String]) -> String {
    codeRequirement(identifiers: identifiers, team: signingTeam())
}

/// Code-signing requirement matching any helper binary signed by the same Apple team (such as
/// `guesthouse-pvg-host`), or `nil` for ad-hoc/unsigned builds.
nonisolated func teamPeerRequirement() -> String? {
    guard let team = signingTeam(), !team.isEmpty,
          team.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber) })
    else { return nil }
    return "anchor apple generic and certificate leaf[subject.OU] = \"\(team)\""
}

/// The requirement for `identifier`, signed by `team` when there is one. A team identifier is
/// letters and digits; anything else is taken for no team, as it is no team Apple gives.
nonisolated func codeRequirement(identifier: String, team: String?) -> String {
    codeRequirement(identifiers: [identifier], team: team)
}

nonisolated func codeRequirement(identifiers: [String], team: String?) -> String {
    let named: String
    if identifiers.count == 1, let only = identifiers.first {
        named = "identifier \"\(only)\""
    } else {
        let clauses = identifiers.map { "identifier \"\($0)\"" }.joined(separator: " or ")
        named = "(\(clauses))"
    }
    guard let team, !team.isEmpty, team.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber) }) else {
        return named
    }
    return "\(named) and anchor apple generic and certificate leaf[subject.OU] = \"\(team)\""
}

/// The team this program is signed by, or nil when it is signed ad hoc or not at all.
nonisolated func signingTeam() -> String? {
    var code: SecCode?
    guard SecCodeCopySelf([], &code) == errSecSuccess, let code else { return nil }
    var staticCode: SecStaticCode?
    guard SecCodeCopyStaticCode(code, [], &staticCode) == errSecSuccess, let staticCode else { return nil }
    var information: CFDictionary?
    let flags = SecCSFlags(rawValue: kSecCSSigningInformation)
    guard SecCodeCopySigningInformation(staticCode, flags, &information) == errSecSuccess,
        let information = information as? [String: Any]
    else { return nil }
    return information[kSecCodeInfoTeamIdentifier as String] as? String
}

/// Whether this program carries a Developer ID signature: the one fact that decides whether the
/// app and the agent run only the programs of their own bundle, and whether the agent answers on
/// its team-checked XPC route only. Ad hoc and unsigned builds (CI, the lab) are not signed here.
nonisolated func isSignedBuild() -> Bool {
    signedBuild
}

/// Read once: a program's signature does not change while it runs.
private nonisolated let signedBuild: Bool = signingTeam() != nil
