use std::path::PathBuf;

use pst2md::archive::PstArchive;

#[test]
fn reads_real_pst_with_attachments() {
    let Some(path) = std::env::var_os("PST2MD_TEST_PST").map(PathBuf::from) else {
        eprintln!("skipping: PST2MD_TEST_PST is not set");
        return;
    };
    if !path.is_file() {
        eprintln!("skipping: fixture does not exist");
        return;
    }

    let archive = PstArchive::open(&path).expect("open archive");
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let count = archive.count_entries(&cancel).expect("count entries");
    assert!(count > 0, "expected at least one item");
    println!("entries={count} format={}", archive.format());

    let mut read = 0u64;
    let mut with_attachments = 0u64;
    let mut attachment_bytes = 0usize;
    for entry in archive.entries() {
        let Ok(entry) = entry else { continue };
        let mail = archive.read_mail(&entry).expect("read one entry");
        read += 1;
        if !mail.attachments.is_empty() {
            with_attachments += 1;
            attachment_bytes += mail.attachments.iter().map(|a| a.data.len()).sum::<usize>();
            assert!(!mail.attachments[0].filename.is_empty());
        }
        if read >= 50 && with_attachments > 0 {
            break;
        }
    }
    println!(
        "read={read} with_attachments={with_attachments} attachment_bytes={attachment_bytes}"
    );
    assert!(read > 0);
    assert!(with_attachments > 0, "fixture should contain an attachment");
    assert!(attachment_bytes > 0);
}
