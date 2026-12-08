use lzma_rust2::Lzma2Reader;
use sha2::{Digest, Sha256};
use std::{
    env,
    error::Error,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn parse_octal(bytes: &[u8]) -> io::Result<u64> {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    let text =
        std::str::from_utf8(&bytes[..end]).map_err(|_| invalid_data("bad octal encoding"))?;
    u64::from_str_radix(text.trim(), 8).map_err(|_| invalid_data("bad octal number"))
}

fn parse_str(bytes: &[u8]) -> &str {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
}

struct TarHeader {
    data: [u8; 512],
}

impl TarHeader {
    fn read_from(reader: &mut impl Read) -> io::Result<Option<Self>> {
        let mut data = [0; 512];
        let mut read = 0;
        while read < data.len() {
            match reader.read(&mut data[read..])? {
                0 => {
                    if data[..read].iter().all(|byte| *byte == 0) {
                        return Ok(None);
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated tar header",
                    ));
                }
                count => read += count,
            }
        }
        if data.iter().all(|byte| *byte == 0) {
            return Ok(None);
        }
        Ok(Some(Self { data }))
    }

    fn slice(&self, offset: usize, len: usize) -> &[u8] {
        &self.data[offset..offset + len]
    }

    fn checksum(&self) -> u64 {
        self.data
            .iter()
            .enumerate()
            .map(|(index, byte)| {
                if (148..156).contains(&index) {
                    32
                } else {
                    u64::from(*byte)
                }
            })
            .sum()
    }

    fn path(&self) -> String {
        let prefix = parse_str(self.slice(345, 155));
        let name = parse_str(self.slice(0, 100));
        if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        }
    }
}

fn safe_output_path(root: &Path, raw_name: &str) -> io::Result<PathBuf> {
    if raw_name.is_empty()
        || raw_name.contains('\\')
        || raw_name.contains(':')
        || raw_name.starts_with('/')
    {
        return Err(invalid_data(format!(
            "unsafe archive member path {raw_name:?}"
        )));
    }
    let mut relative = PathBuf::new();
    for part in raw_name.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                return Err(invalid_data(format!(
                    "unsafe archive member path {raw_name:?}"
                )))
            }
            normal => relative.push(normal),
        }
    }
    if relative.as_os_str().is_empty() {
        return Err(invalid_data("archive member has no file name"));
    }
    Ok(root.join(relative))
}

fn copy_exact(
    reader: &mut impl Read,
    writer: &mut impl Write,
    size: u64,
    what: &str,
) -> io::Result<()> {
    let copied = io::copy(&mut reader.take(size), writer)?;
    if copied != size {
        return Err(invalid_data(format!(
            "truncated tar entry while reading {what}"
        )));
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[usize::from(byte >> 4)] as char);
        output.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    output
}

fn extract(archive: &Path, output: &Path, expected_hash: &str) -> Result<()> {
    if expected_hash.len() != 64
        || !expected_hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(
            invalid_data("expected sha256 must be 64 lowercase hexadecimal characters").into(),
        );
    }

    let compressed = fs::read(archive)?;
    let actual_hash = hex_lower(&Sha256::digest(&compressed));
    if actual_hash != expected_hash {
        return Err(invalid_data(format!(
            "archive sha256 mismatch: got {actual_hash}, expected {expected_hash}"
        ))
        .into());
    }

    fs::create_dir_all(output)?;
    if fs::read_dir(output)?.next().transpose()?.is_some() {
        return Err(invalid_data(format!(
            "output directory is not empty: {}",
            output.display()
        ))
        .into());
    }

    let input = BufReader::new(File::open(archive)?);
    let mut tar = Lzma2Reader::new(input, 1 << 26, None);
    while let Some(header) = TarHeader::read_from(&mut tar)? {
        if parse_octal(header.slice(148, 8))? != header.checksum() {
            return Err(invalid_data("tar entry checksum does not match").into());
        }

        let member_type = header.data[156];
        let member_name = header.path();
        let target = safe_output_path(output, &member_name)?;
        let size = parse_octal(header.slice(124, 12))?;
        match member_type {
            b'5' => {
                if size != 0 {
                    return Err(invalid_data(format!(
                        "tar directory entry has data: {member_name:?}"
                    ))
                    .into());
                }
                fs::create_dir_all(&target)?;
            }
            0 | b'0' => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut file = BufWriter::new(File::create_new(&target)?);
                copy_exact(&mut tar, &mut file, size, &member_name)?;
                file.flush()?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = parse_octal(header.slice(100, 8))? as u32;
                    fs::set_permissions(&target, fs::Permissions::from_mode(mode & 0o777))?;
                }
                let padding = size.next_multiple_of(512) - size;
                if padding != 0 {
                    copy_exact(&mut tar, &mut io::sink(), padding, "entry padding")?;
                }
            }
            other => {
                return Err(invalid_data(format!(
                    "unsupported tar entry type {other} for {member_name:?}"
                ))
                .into());
            }
        }
    }
    Ok(())
}

fn run() -> Result<()> {
    let args: Vec<String> = env::args().collect();
    if args.len() != 4 {
        return Err(invalid_data(
            "usage: tiktools-release-ort-extract <archive.tar.lzma2> <output-dir> <sha256>",
        )
        .into());
    }
    extract(Path::new(&args[1]), Path::new(&args[2]), &args[3])
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ort-extract: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lzma_rust2::{Lzma2Options, Lzma2Writer};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn put_octal(header: &mut [u8; 512], offset: usize, len: usize, value: u64) {
        let text = format!("{value:0width$o}", width = len - 1);
        header[offset..offset + len - 1].copy_from_slice(text.as_bytes());
        header[offset + len - 1] = 0;
    }

    fn tar_file_entry(name: &str, payload: &[u8]) -> Vec<u8> {
        assert!(name.len() <= 100);
        let mut header = [0; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        put_octal(&mut header, 100, 8, 0o644);
        put_octal(&mut header, 124, 12, payload.len() as u64);
        header[148..156].fill(b' ');
        header[156] = b'0';
        let checksum = header.iter().copied().map(u64::from).sum::<u64>();
        put_octal(&mut header, 148, 8, checksum);

        let mut archive = header.to_vec();
        archive.extend_from_slice(payload);
        archive.resize(512 + payload.len().next_multiple_of(512), 0);
        archive
    }

    fn tar_archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = Vec::new();
        for (name, payload) in entries {
            archive.extend_from_slice(&tar_file_entry(name, payload));
        }
        archive.resize(archive.len() + 1024, 0);
        archive
    }

    fn compress_lzma2(input: &[u8]) -> Vec<u8> {
        let mut writer = Lzma2Writer::new(Vec::new(), Lzma2Options::default());
        writer.write_all(input).unwrap();
        writer.finish().unwrap()
    }

    fn temp_test_dir(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = env::temp_dir().join(format!(
            "ort-extract-{name}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn write_fixture(directory: &Path, member_name: &str) -> (PathBuf, String) {
        let compressed = compress_lzma2(&tar_archive(&[(member_name, b"extract-ort fixture")]));
        let hash = hex_lower(&Sha256::digest(&compressed));
        let archive = directory.join("fixture.tar.lzma2");
        fs::write(&archive, compressed).unwrap();
        (archive, hash)
    }

    #[test]
    fn extracts_a_raw_lzma2_tar_after_verifying_sha256() {
        let directory = temp_test_dir("valid");
        let (archive, hash) = write_fixture(&directory, "payload.txt");
        let output = directory.join("out");
        extract(&archive, &output, &hash).unwrap();
        assert_eq!(
            fs::read(output.join("payload.txt")).unwrap(),
            b"extract-ort fixture"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn rejects_path_traversal_before_writing_outside_the_output_directory() {
        let directory = temp_test_dir("traversal");
        let (archive, hash) = write_fixture(&directory, "../evil.txt");
        let output = directory.join("out");
        let error = extract(&archive, &output, &hash).unwrap_err().to_string();
        assert!(error.contains("unsafe archive member path"), "{error}");
        assert!(!directory.join("evil.txt").exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn rejects_a_checksum_mismatch_before_extraction() {
        let directory = temp_test_dir("checksum");
        let (archive, _) = write_fixture(&directory, "payload.txt");
        let output = directory.join("out");
        let error = extract(&archive, &output, &"0".repeat(64))
            .unwrap_err()
            .to_string();
        assert!(error.contains("archive sha256 mismatch"), "{error}");
        assert!(!output.join("payload.txt").exists());
        fs::remove_dir_all(directory).unwrap();
    }
}
