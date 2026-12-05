//! Raw attachment and body access for PST/OST messages.
//!
//! `pst-markdown` gives us robust streaming iteration and mail rendering, but
//! deliberately does not expose attachment bytes. This module opens the same
//! archive through Microsoft's `outlook-pst` parser and reads the attachment
//! subnodes (plus the richer HTML body) for one message at a time. It does not
//! mutate the archive.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::rc::Rc;

use anyhow::{Context, Result, bail};
use encoding_rs::{BIG5, EUC_KR, GB18030, GBK, SHIFT_JIS, UTF_8, WINDOWS_1250, WINDOWS_1251, WINDOWS_1252, WINDOWS_1253, WINDOWS_1254, WINDOWS_1255, WINDOWS_1256, WINDOWS_1257, WINDOWS_1258, WINDOWS_874};
use outlook_pst::ltp::prop_context::PropertyValue;
use outlook_pst::messaging::attachment::{
    AnsiAttachment, Attachment, AttachmentData, UnicodeAttachment,
};
use outlook_pst::messaging::message::{AnsiMessage, Message, UnicodeMessage};
use outlook_pst::messaging::store::{AnsiStore, Store, UnicodeStore};
use outlook_pst::ndb::node_id::NodeId;
use outlook_pst::{AnsiPstFile, UnicodePstFile};

use crate::utils::strip_illegal_xml_control;

pub const DEFAULT_CODE_PAGE: u32 = 1252;

const PID_TAG_BODY: u16 = 0x1000;
const PID_TAG_HTML: u16 = 0x1013;
const PID_TAG_MESSAGE_CODEPAGE: u16 = 0x3FFD;
const PID_TAG_INTERNET_CODEPAGE: u16 = 0x3FDE;

const PID_TAG_ATTACH_FILENAME: u16 = 0x3704;
const PID_TAG_ATTACH_LONG_FILENAME: u16 = 0x3707;
const PID_TAG_DISPLAY_NAME: u16 = 0x3001;
const PID_TAG_ATTACH_MIME_TAG: u16 = 0x370E;
const PID_TAG_ATTACH_CONTENT_ID: u16 = 0x3712;
const PID_TAG_ATTACH_CONTENT_LOCATION: u16 = 0x3713;
const PID_TAG_ATTACH_FLAGS: u16 = 0x3714;
const PID_TAG_ATTACHMENT_HIDDEN: u16 = 0x7FFE;

#[derive(Debug, Clone)]
pub struct RawAttachment {
    pub filename: String,
    pub content_type: Option<String>,
    pub data: Vec<u8>,
    pub is_inline: bool,
}

#[derive(Debug, Default)]
pub struct RawContent {
    pub body_html: Option<String>,
    pub body_text: Option<String>,
    pub attachments: Vec<RawAttachment>,
    pub warnings: Vec<String>,
}

pub struct RawPst {
    store: AnyStore,
}

enum AnyStore {
    Unicode(Rc<UnicodeStore>),
    Ansi(Rc<AnsiStore>),
}

impl RawPst {
    pub fn open(path: &std::path::Path) -> Result<Self> {
        let mut file = File::open(path)
            .with_context(|| format!("could not open PST for attachment extraction: {}", path.display()))?;
        let mut header = [0u8; 12];
        file.read_exact(&mut header)
            .context("could not read the PST header")?;
        if &header[..4] != b"!BDN" {
            bail!("not an Outlook PST/OST file");
        }
        let version = u16::from_le_bytes([header[10], header[11]]);
        file.seek(SeekFrom::Start(0))?;
        let store = match version {
            14 | 15 => {
                let pst = AnsiPstFile::read_from(Box::new(file))
                    .context("could not parse ANSI PST file")?;
                AnyStore::Ansi(AnsiStore::read(Rc::new(pst))?)
            }
            23 | 36 => {
                let pst = UnicodePstFile::read_from(Box::new(file))
                    .context("could not parse Unicode PST/OST file")?;
                AnyStore::Unicode(UnicodeStore::read(Rc::new(pst))?)
            }
            other => bail!("unsupported PST format version {other}"),
        };
        Ok(Self { store })
    }

    /// Read message bodies and attachments for one item node id.
    pub fn read_message(&self, node_id: u32) -> Result<RawContent> {
        match &self.store {
            AnyStore::Unicode(store) => {
                let entry_id = store
                    .properties()
                    .make_entry_id(NodeId::from(node_id))
                    .context("invalid message node id")?;
                let message = UnicodeMessage::read(store.clone(), &entry_id, None)
                    .context("could not open message for raw extraction")?;
                Ok(extract_raw(
                    message,
                    |message, sub_node| {
                        UnicodeAttachment::read(message, sub_node, None)
                            .map(|attachment| attachment as Rc<dyn Attachment>)
                    },
                ))
            }
            AnyStore::Ansi(store) => {
                let entry_id = store
                    .properties()
                    .make_entry_id(NodeId::from(node_id))
                    .context("invalid message node id")?;
                let message = AnsiMessage::read(store.clone(), &entry_id, None)
                    .context("could not open message for raw extraction")?;
                Ok(extract_raw(
                    message,
                    |message, sub_node| {
                        AnsiAttachment::read(message, sub_node, None)
                            .map(|attachment| attachment as Rc<dyn Attachment>)
                    },
                ))
            }
        }
    }
}

fn extract_raw<M, F>(message: Rc<M>, read_attachment: F) -> RawContent
where
    M: Message + 'static,
    F: Fn(Rc<M>, NodeId) -> std::io::Result<Rc<dyn Attachment>>,
{
    let mut content = RawContent::default();
    let properties = message.properties();
    let code_page = integer(properties.get(PID_TAG_MESSAGE_CODEPAGE))
        .or_else(|| integer(properties.get(PID_TAG_INTERNET_CODEPAGE)))
        .unwrap_or(DEFAULT_CODE_PAGE as i64) as u32;

    if let Some(value) = properties.get(PID_TAG_HTML) {
        if let Some(text) = decode_binary_or_string(value, code_page) {
            content.body_html = Some(strip_illegal_xml_control(&text));
        }
    }
    if let Some(value) = properties.get(PID_TAG_BODY) {
        if let Some(text) = decode_binary_or_string(value, code_page) {
            content.body_text = Some(strip_illegal_xml_control(&text));
        }
    }

    let Some(table) = message.attachment_table() else {
        return content;
    };
    let ids: Vec<u32> = table.rows_matrix().map(|row| u32::from(row.id())).collect();
    for (index, id) in ids.into_iter().enumerate() {
        match read_attachment(message.clone(), NodeId::from(id)) {
            Ok(attachment) => match attachment_from(&*attachment, code_page, index) {
                Some(raw) => content.attachments.push(raw),
                None => content
                    .warnings
                    .push(format!("Attachment #{} had no extractable payload.", index + 1)),
            },
            Err(error) => content
                .warnings
                .push(format!("Could not read attachment #{}: {error}", index + 1)),
        }
    }
    content
}

fn attachment_from(
    attachment: &dyn Attachment,
    code_page: u32,
    index: usize,
) -> Option<RawAttachment> {
    let props = attachment.properties();
    let filename = string_prop(props.get(PID_TAG_ATTACH_LONG_FILENAME), code_page)
        .or_else(|| string_prop(props.get(PID_TAG_ATTACH_FILENAME), code_page))
        .or_else(|| string_prop(props.get(PID_TAG_DISPLAY_NAME), code_page))
        .unwrap_or_else(|| format!("attachment-{}.bin", index + 1));
    let content_type = string_prop(props.get(PID_TAG_ATTACH_MIME_TAG), code_page);
    let content_id = string_prop(props.get(PID_TAG_ATTACH_CONTENT_ID), code_page);
    let content_location = string_prop(props.get(PID_TAG_ATTACH_CONTENT_LOCATION), code_page);
    let hidden = boolean_prop(props.get(PID_TAG_ATTACHMENT_HIDDEN)).unwrap_or(false);
    let attach_flags = integer(props.get(PID_TAG_ATTACH_FLAGS)).unwrap_or(0);
    let is_inline = hidden
        || content_id.as_ref().is_some_and(|value| !value.is_empty())
        || content_location.as_ref().is_some_and(|value| !value.is_empty())
        || (attach_flags & 0x0000_0004) != 0;

    let data = match attachment.data()? {
        AttachmentData::Binary(binary) => binary.buffer().to_vec(),
        AttachmentData::Message(_) => {
            // Embedded messages are unusual as file attachments; the mail itself
            // is still indexed. Keep an explicit zero-byte marker so the UI can
            // show that something was present but not silently synth an EML.
            Vec::new()
        }
    };
    let method = props.attachment_method().ok();
    if data.is_empty() && matches!(method, Some(2 | 4 | 7)) {
        return None;
    }
    Some(RawAttachment {
        filename,
        content_type,
        data,
        is_inline,
    })
}

fn decode_binary_or_string(value: &PropertyValue, code_page: u32) -> Option<String> {
    match value {
        PropertyValue::Unicode(value) => {
            Some(String::from_utf16_lossy(value.buffer()).trim_end_matches('\0').to_string())
        }
        PropertyValue::String8(value) => {
            Some(decode(value.buffer(), code_page).trim_end_matches('\0').to_string())
        }
        PropertyValue::Binary(value) => Some(decode(value.buffer(), code_page)),
        _ => None,
    }
}

pub fn string_prop(value: Option<&PropertyValue>, code_page: u32) -> Option<String> {
    let value = value?;
    let text = match value {
        PropertyValue::Unicode(value) => {
            String::from_utf16_lossy(value.buffer()).trim_end_matches('\0').to_string()
        }
        PropertyValue::String8(value) => {
            decode(value.buffer(), code_page).trim_end_matches('\0').to_string()
        }
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

fn integer(value: Option<&PropertyValue>) -> Option<i64> {
    match value? {
        PropertyValue::Integer16(value) => Some(i64::from(*value)),
        PropertyValue::Integer32(value) => Some(i64::from(*value)),
        PropertyValue::Integer64(value) => Some(*value),
        _ => None,
    }
}

fn boolean_prop(value: Option<&PropertyValue>) -> Option<bool> {
    match value? {
        PropertyValue::Boolean(value) => Some(*value),
        PropertyValue::Integer16(value) => Some(*value != 0),
        PropertyValue::Integer32(value) => Some(*value != 0),
        _ => None,
    }
}

pub fn decode(bytes: &[u8], code_page: u32) -> String {
    if matches!(code_page, 65001 | 20127) {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let encoding = match code_page {
        874 => WINDOWS_874,
        932 => SHIFT_JIS,
        936 => GBK,
        949 => EUC_KR,
        950 => BIG5,
        1250 => WINDOWS_1250,
        1251 => WINDOWS_1251,
        1252 => WINDOWS_1252,
        1253 => WINDOWS_1253,
        1254 => WINDOWS_1254,
        1255 => WINDOWS_1255,
        1256 => WINDOWS_1256,
        1257 => WINDOWS_1257,
        1258 => WINDOWS_1258,
        54936 => GB18030,
        _ => WINDOWS_1252,
    };
    let (text, _, _) = encoding.decode(bytes);
    text.into_owned()
}

#[allow(dead_code)]
fn _keep_utf8_referenced() -> &'static encoding_rs::Encoding {
    UTF_8
}
