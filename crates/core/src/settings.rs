//! The local preferences, one UTF-8 key=value per line. A malformed file must
//! stay available for repair. Only the caller may decide to use the defaults.
use std::collections::HashSet;
use std::io;

pub const MAX_BYTES: usize = 64 << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub recent: bool,
    pub single_row: bool,
    pub backup: bool,
    pub font_size: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self { recent: true, single_row: false, backup: true, font_size: 15 }
    }
}

fn invalid(line: usize, why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("設定檔第 {line} 行：{why}"))
}

fn line_at(bytes: &[u8], offset: usize) -> usize {
    1 + bytes.iter().take(offset).filter(|&&b| b == b'\n').count()
}

impl Settings {
    /// Produce a settings file only when the reader will accept it.
    pub fn try_encode(&self) -> io::Result<Vec<u8>> {
        let bytes = self.encode();
        Self::decode(&bytes)?;
        Ok(bytes)
    }

    /// Raw serialization. Use try_encode when saving user preferences.
    pub fn encode(&self) -> Vec<u8> {
        let Self { recent, single_row, backup, font_size } = self;
        format!(
            "version=1\r\nrecent={recent}\r\nsingle_row={single_row}\r\nbackup={backup}\r\nfont_size={font_size}\r\n"
        )
        .into_bytes()
    }

    /// An optional UTF-8 BOM, blank lines and # comments are accepted. Only the
    /// version is required. Unknown keys and conflicting copies are errors.
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        Self::parse(bytes, false)
    }

    /// A file truncated between lines must not turn either kind of
    /// history back on. The caller handles a wholly absent file separately.
    pub fn decode_persisted(bytes: &[u8]) -> io::Result<Self> {
        Self::parse(bytes, true)
    }

    fn parse(bytes: &[u8], persisted: bool) -> io::Result<Self> {
        if bytes.len() > MAX_BYTES {
            return Err(invalid(line_at(bytes, MAX_BYTES), "檔案超過 64 KiB"));
        }
        let text =
            std::str::from_utf8(bytes).map_err(|e| invalid(line_at(bytes, e.valid_up_to()), "請使用 UTF-8 編碼"))?;
        let mut settings = Self::default();
        let mut seen = HashSet::new();
        for (index, line) in text.strip_prefix('\u{feff}').unwrap_or(text).lines().enumerate() {
            let bad = |why| invalid(index + 1, why);
            if line.chars().any(|c| c.is_control() && c != '\t') {
                return Err(bad("含有不允許的控制字元"));
            }
            let field = line.split_once('#').map_or(line, |(field, _)| field).trim();
            if field.is_empty() {
                continue;
            }
            let (key, value) = field.split_once('=').ok_or_else(|| bad("請以「名稱=值」填寫"))?;
            let (key, value) = (key.trim(), value.trim());
            if !seen.insert(key) {
                return Err(bad("設定項目重複"));
            }
            let boolean = || value.parse::<bool>().map_err(|_| bad("請填 true 或 false"));
            match key {
                "version" if value == "1" => {}
                "version" => return Err(bad("不支援此設定檔版本")),
                "recent" => settings.recent = boolean()?,
                "single_row" => settings.single_row = boolean()?,
                "backup" => settings.backup = boolean()?,
                "font_size" => {
                    settings.font_size = value
                        .parse::<u32>()
                        .ok()
                        .filter(|n| (8..=40).contains(n))
                        .ok_or_else(|| bad("字級須為 8 到 40 的整數"))?;
                }
                _ => return Err(bad("無法辨識設定名稱")),
            }
        }
        if !seen.contains("version") {
            return Err(invalid(1, "請加入 version=1"));
        }
        if persisted && !(seen.contains("recent") && seen.contains("backup")) {
            return Err(invalid(text.lines().count() + 1, "請明確指定 recent 和 backup"));
        }
        Ok(settings)
    }
}
