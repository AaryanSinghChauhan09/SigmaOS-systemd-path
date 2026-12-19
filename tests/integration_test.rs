// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]

use systemd_path::{glob_match, parse_path_unit};

#[test]
fn glob_match_and_parse_path_unit() {
    // Arrange
    let unit = "[Path]\nPathChanged=/etc/sigmaos.conf\n";

    // Act
    let parsed = parse_path_unit("sigma.path", unit);

    // Assert
    assert!(glob_match("*.conf", "sigmaos.conf"));
    assert!(!glob_match("*.conf", "sigmaos.toml"));
    assert_eq!(parsed.watches.len(), 1);
}
