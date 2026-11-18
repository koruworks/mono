// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn own_copy_basis_header_is_required_for_attachment_requests_and_compares_exactly() {
    let name = koru_store_wire::OWN_COPY_BASIS_HEADER;
    let mut headers = HeaderMap::new();
    assert!(expected_basis(&headers).unwrap().is_none());
    assert!(required_basis(&headers).is_err());
    headers.insert(name, HeaderValue::from_static("an invalid basis"));
    assert!(expected_basis(&headers).is_err());
    let token = OwnCopyBasisV1::from_bytes([0x41; 32]);
    let field = HeaderValue::from_str(&token.key()).unwrap();
    headers.insert(name, field.clone());
    assert_eq!(required_basis(&headers).unwrap(), token);
    headers.append(name, field);
    assert!(required_basis(&headers).is_err());
}
