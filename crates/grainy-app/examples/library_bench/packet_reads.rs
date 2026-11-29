//! Compare complete, validated packet reads on four threads,
//! with reader locking and a second JPEG decode varied independently.
use super::{Path, Results};
use grainy_catalog::preview;
use sha2::{Digest, Sha256};
use std::{sync::RwLock, time::Instant};

#[derive(Clone, Copy)]
enum Reader {
    Original,
    Serialized,
    Concurrent,
}

impl Reader {
    fn label(self) -> &'static str {
        match self {
            Self::Original => "packet-original-double-decode",
            Self::Serialized => "packet-single-decode-serialized",
            Self::Concurrent => "packet-single-decode-concurrent",
        }
    }
}

enum Packet {
    Compressed(Vec<u8>),
    Decoded(image::DynamicImage),
}

fn read(folder: &Path, id: i64, reader: Reader, publication: &RwLock<()>) -> Vec<u8> {
    let inspect = || {
        let snapshot = preview::snapshot(folder, id, true).unwrap();
        if matches!(reader, Reader::Original) {
            let packet = preview::inspect_snapshot(folder, id, snapshot).unwrap();
            assert_eq!(packet.state["rebuild"], false);
            Packet::Compressed(packet.image.unwrap())
        } else {
            let mut decoded = None;
            let packet =
                preview::inspect_snapshot_with_image(folder, id, snapshot, |image| decoded = Some(image)).unwrap();
            assert_eq!(packet.state["rebuild"], false);
            Packet::Decoded(decoded.unwrap())
        }
    };
    let packet = if matches!(reader, Reader::Concurrent) {
        let _read = publication.read().unwrap();
        inspect()
    } else {
        let _exclusive = publication.write().unwrap();
        inspect()
    };
    match packet {
        Packet::Compressed(bytes) => grainy_app::thumbjpeg::decode(&bytes).unwrap().2,
        Packet::Decoded(image) => image.into_rgba8().into_raw(),
    }
}

pub(super) fn measure(folder: &Path, results: &mut Results) {
    let publication = RwLock::new(());
    let mut expected = None;
    let readers = [Reader::Original, Reader::Serialized, Reader::Concurrent];
    // Warm once and rotate nine timed trials per reader on precisely the same 40 packets.
    for round in 0..10 {
        for offset in 0..readers.len() {
            let reader = readers[(round + offset) % readers.len()];
            let start = Instant::now();
            let images = std::thread::scope(|scope| {
                let workers: Vec<_> = (0..4)
                    .map(|lane| {
                        let lock = &publication;
                        scope.spawn(move || {
                            (1 + lane..=40).step_by(4).map(|id| read(folder, id, reader, lock)).collect::<Vec<_>>()
                        })
                    })
                    .collect();
                workers.into_iter().flat_map(|worker| worker.join().unwrap()).collect::<Vec<_>>()
            });
            if round != 0 {
                results.record(reader.label(), start);
            }
            let mut digest = Sha256::new();
            for image in images {
                digest.update(image);
            }
            let hash = format!("{:x}", digest.finalize());
            assert_eq!(expected.get_or_insert_with(|| hash.clone()), &hash);
        }
    }
    println!("sha256 packet-read {}", expected.unwrap());
}
