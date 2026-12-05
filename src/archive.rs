use std::io::{ErrorKind, Read};
use std::path::Path;

use anyhow::{Result, anyhow};
use pst_markdown::{Entries, Pst};

use crate::pstraw::{RawAttachment, RawPst};

pub(crate) fn has_archive_signature(path: &Path) -> std::io::Result<bool> {
    let mut header = [0; 12];
    match std::fs::File::open(path)?.read_exact(&mut header) {
        Ok(()) => Ok(&header[..4] == b"!BDN"),
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

#[derive(Debug, Default)]
pub struct ArchiveMail {
    pub node_id: u32,
    pub folder_id: u32,
    pub folder: String,
    pub subject: String,
    pub sender_name: String,
    pub sender_address: String,
    pub recipients_to: Vec<String>,
    pub recipients_cc: Vec<String>,
    pub date_utc: Option<String>,
    pub message_id: Option<String>,
    pub body_html: Option<String>,
    pub body_text: Option<String>,
    pub attachments: Vec<RawAttachment>,
    pub raw_size: i64,
    pub warnings: Vec<String>,
}

pub struct PstArchive {
    mail: Pst,
    raw: Option<RawPst>,
    raw_open_error: Option<String>,
}

impl PstArchive {
    pub fn open(path: &Path) -> Result<Self> {
        let mail = Pst::open(path)
            .map_err(|error| anyhow!("could not open the PST/OST file: {error}"))?;
        let (raw, raw_open_error) = match RawPst::open(path) {
            Ok(raw) => (Some(raw), None),
            Err(error) => (None, Some(format!("Attachment extraction unavailable: {error}"))),
        };
        Ok(Self { mail, raw, raw_open_error })
    }

    pub fn format(&self) -> String {
        format!("{:?}", self.mail.format())
    }

    pub fn entries(&self) -> Entries<'_> {
        self.mail.entries()
    }

    /// Count listing entries without opening messages. Errors are counted as
    /// items too, so progress remains monotone with the processing pass.
    pub fn count_entries(&self, cancel: &std::sync::atomic::AtomicBool) -> Result<u64> {
        let mut total = 0u64;
        for item in self.mail.entries() {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            total += 1;
            let _ = item;
        }
        Ok(total)
    }

    pub fn read_mail(&self, entry: &pst_markdown::Entry) -> Result<ArchiveMail> {
        let item = self
            .mail
            .read(entry)
            .map_err(|error| anyhow!("could not read message: {error}"))?;
        let folder = entry.folder.join("/");
        let sender = item.mail.from.first();
        let (sender_name, sender_address) = match sender {
            Some(mailbox) => {
                let address = mailbox.address.trim();
                let name = mailbox.name.clone().unwrap_or_default().trim().to_string();
                let valid_email = is_smtp_address(address);
                let sender_name = if !name.is_empty() {
                    name
                } else {
                    address.to_string()
                };
                (sender_name, if valid_email { address.to_string() } else { String::new() })
            }
            None => (String::new(), String::new()),
        };

        let raw = if let Some(raw_pst) = &self.raw {
            match raw_pst.read_message(entry.id) {
                Ok(content) => content,
                Err(error) => {
                    let mut fallback = crate::pstraw::RawContent::default();
                    fallback
                        .warnings
                        .push(format!("Could not extract raw body/attachments: {error}"));
                    fallback
                }
            }
        } else {
            let mut fallback = crate::pstraw::RawContent::default();
            if let Some(error) = &self.raw_open_error {
                fallback.warnings.push(error.clone());
            }
            fallback
        };

        let body_html = raw.body_html;
        let body_text = raw.body_text.or_else(|| {
            if item.mail.body.trim().is_empty() {
                None
            } else {
                Some(item.mail.body.clone())
            }
        });
        let attachments = raw.attachments;
        let raw_size = entry
            .size
            .map(i64::from)
            .unwrap_or_else(|| attachments.iter().map(|attachment| attachment.data.len() as i64).sum());

        Ok(ArchiveMail {
            node_id: entry.id,
            folder_id: entry.folder_id,
            folder,
            subject: item.mail.subject.unwrap_or_default().trim().to_string(),
            sender_name,
            sender_address,
            recipients_to: item.mail.to.iter().map(format_mailbox).collect(),
            recipients_cc: item.mail.cc.iter().map(format_mailbox).collect(),
            date_utc: item.sent_at,
            message_id: item.mail.message_id,
            body_html,
            body_text,
            attachments,
            raw_size,
            warnings: raw.warnings,
        })
    }
}

fn format_mailbox(mailbox: &mail_markdown::Mailbox) -> String {
    let address = mailbox.address.trim();
    let name = mailbox.name.as_deref().unwrap_or("").trim();
    if is_smtp_address(address) {
        if !name.is_empty() && !name.eq_ignore_ascii_case(address) {
            format!("{name} <{address}>")
        } else {
            address.to_string()
        }
    } else if !name.is_empty() {
        name.to_string()
    } else if !address.is_empty() {
        address.to_string()
    } else {
        String::new()
    }
}

fn is_smtp_address(value: &str) -> bool {
    value.contains('@')
        && !value.starts_with('/')
        && !value.contains("/O=")
        && !value.contains("/CN=")
}
