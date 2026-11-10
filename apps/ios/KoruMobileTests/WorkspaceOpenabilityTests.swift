// SPDX-License-Identifier: MPL-2.0

import XCTest
@testable import KoruMobile

final class WorkspaceOpenabilityTests: XCTestCase {
    func testAbsentAndFutureStatusNeverAuthorizeOpen() {
        for raw in [0, 2, 3, -1, 99] {
            XCTAssertFalse((WorkspaceOpenability(rawValue: raw) ?? .unavailable).canOpen)
        }
        XCTAssertTrue(WorkspaceOpenability.privateCompatible.canOpen)
        let workspace = Workspace(id: WorkspaceID(), profileID: ProfileID(), title: "Retained")
        XCTAssertFalse(workspace.openability.canOpen)
    }
}
