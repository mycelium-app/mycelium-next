#![allow(clippy::unwrap_used)]

use std::io::{Read, Write};

use super::*;

#[test]
fn a_descriptor_arrives_and_works() {
    let (control, service) = BlockingStream::pair().unwrap();
    let (screen, mut peer) = BlockingStream::pair().unwrap();
    send_descriptor(&service, screen.as_fd()).unwrap();

    let received = receive_descriptor(&control).unwrap().unwrap();
    peer.write_all(b"RFB").unwrap();
    let mut header = [0; 3];
    BlockingStream::from(received)
        .read_exact(&mut header)
        .unwrap();

    assert_eq!(&header, b"RFB");
}

#[test]
fn words_instead_of_a_descriptor_are_the_error() {
    let (control, mut service) = BlockingStream::pair().unwrap();
    service.write_all(b"sway did not start").unwrap();

    let error = receive_descriptor(&control).unwrap_err();

    assert_eq!(error.to_string(), "sway did not start");
}

#[test]
fn a_closed_end_has_no_more_descriptors() {
    let (control, service) = BlockingStream::pair().unwrap();
    drop(service);

    assert!(receive_descriptor(&control).unwrap().is_none());
}
