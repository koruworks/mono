// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn strict_cli_parser_accepts_only_root() {
    assert_eq!(parse(Vec::<String>::new()), Ok(Options { root: None }));
    assert_eq!(
        parse(["--root".into(), "/tmp/koru".into()]),
        Ok(Options {
            root: Some(PathBuf::from("/tmp/koru"))
        })
    );
    assert!(parse(["--root".into()]).is_err());
    assert!(parse(["--root".into(), "--other".into()]).is_err());
    assert!(parse(["--unknown".into()]).is_err());
}
