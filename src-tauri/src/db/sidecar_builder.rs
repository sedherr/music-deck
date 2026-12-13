//! Offline `MDVC` v1 (`vectors_v1.bin`) sidecar builder from NumPy `.npz` / `.npy` embeddings.
//!
//! Reads uncompressed (`ZIP_STORED`) `.npz` archives produced by `music-core` (e.g.
//! `clap_embeddings_raw.npz` containing `track_ids.npy` `<U<n>` and `vectors.npy` `(N, 512)` or
//! `(N, 256)` `<f4`), optionally applies `codec_proj.npy` (`(512, 512)` or `(256, 512)` `<f4`),
//! projects 512-D -> 256-D deterministically, groups multi-phrase rows per `track_id`, and writes
//! `vectors_v1.bin` via [`MdvcBuilder::build_to_file`].
//!
//! Invoked via CLI:
//! `music-deck --build-sidecar --npz <in.npz> --out <vectors_v1.bin> [--proj <codec_proj.npy>] [--ivf-k 256]`

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::db::smart_crate::track_id_blake3_128;
use crate::db::vector_sidecar::{normalize_256, MdvcBuilder, MdvcHeader, MDVC_DIM};

const ZIP_LOCAL_SIG: u32 = 0x0403_4B50;
const ZIP_CD_SIG: u32 = 0x0201_4B50;
const ZIP_EOCD_SIG: u32 = 0x0605_4B50;

/// Parsed NumPy `.npy` header metadata.
#[derive(Debug, Clone)]
struct NpyHeader {
    descr: String,
    fortran_order: bool,
    shape: Vec<usize>,
    data_offset: usize,
}

fn parse_npy_header(bytes: &[u8]) -> Result<NpyHeader, String> {
    if bytes.len() < 10 || &bytes[0..6] != b"\x93NUMPY" {
        return Err("invalid .npy magic header".into());
    }
    let major = bytes[6];
    let (hdr_len, hdr_start) = match major {
        1 => (u16::from_le_bytes([bytes[8], bytes[9]]) as usize, 10usize),
        2 | 3 => {
            if bytes.len() < 12 {
                return Err("truncated .npy v2 header".into());
            }
            (
                u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize,
                12usize,
            )
        }
        other => return Err(format!("unsupported .npy major version: {other}")),
    };
    let data_offset = hdr_start + hdr_len;
    if bytes.len() < data_offset {
        return Err("truncated .npy header payload".into());
    }
    let hdr_str = std::str::from_utf8(&bytes[hdr_start..data_offset])
        .map_err(|e| format!("non-UTF8 .npy header: {e}"))?;

    let descr = extract_quoted_field(hdr_str, "'descr'")
        .or_else(|| extract_quoted_field(hdr_str, "\"descr\""))
        .ok_or_else(|| format!("missing descr in .npy header: {hdr_str}"))?;
    let fortran_order = hdr_str.contains("'fortran_order': True")
        || hdr_str.contains("\"fortran_order\": True");
    let shape = extract_shape(hdr_str)?;
    Ok(NpyHeader {
        descr,
        fortran_order,
        shape,
        data_offset,
    })
}

fn extract_quoted_field(s: &str, key: &str) -> Option<String> {
    let idx = s.find(key)?;
    let after = &s[idx + key.len()..];
    let colon = after.find(':')?;
    let rest = after[colon + 1..].trim_start();
    let quote = rest.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let inner = &rest[1..];
    let end = inner.find(quote)?;
    Some(inner[..end].to_string())
}

fn extract_shape(s: &str) -> Result<Vec<usize>, String> {
    let idx = s
        .find("'shape'")
        .or_else(|| s.find("\"shape\""))
        .ok_or_else(|| format!("missing shape in .npy header: {s}"))?;
    let after = &s[idx..];
    let lparen = after.find('(').ok_or("missing '(' in .npy shape")?;
    let rparen = after[lparen + 1..]
        .find(')')
        .ok_or("missing ')' in .npy shape")?;
    let body = &after[lparen + 1..lparen + 1 + rparen];
    let mut dims = Vec::new();
    for part in body.split(',') {
        let t = part.trim();
        if t.is_empty() {
            continue;
        }
        dims.push(
            t.parse::<usize>()
                .map_err(|e| format!("invalid .npy shape dim '{t}': {e}"))?,
        );
    }
    Ok(dims)
}

fn read_u16_le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn read_u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// Reads named entries from an uncompressed (`ZIP_STORED`) `.npz` archive.
fn read_npz_stored_entries(path: &Path, wanted: &[&str]) -> Result<HashMap<String, Vec<u8>>, String> {
    let mut f = File::open(path).map_err(|e| format!("open npz {}: {e}", path.display()))?;
    let file_len = f
        .metadata()
        .map_err(|e| format!("stat npz {}: {e}", path.display()))?
        .len();
    if file_len < 22 {
        return Err("file too small to be a valid .npz/.zip archive".into());
    }
    let tail_len = file_len.min(65_557) as usize;
    f.seek(SeekFrom::Start(file_len - tail_len as u64))
        .map_err(|e| e.to_string())?;
    let mut tail = vec![0u8; tail_len];
    f.read_exact(&mut tail).map_err(|e| e.to_string())?;

    let mut eocd_pos = None;
    for i in (0..=tail_len.saturating_sub(22)).rev() {
        if read_u32_le(&tail, i) == ZIP_EOCD_SIG {
            eocd_pos = Some(i);
            break;
        }
    }
    let eocd = eocd_pos.ok_or("EOCD signature not found in .npz archive")?;
    let cd_entries = read_u16_le(&tail, eocd + 10) as usize;
    let cd_size = read_u32_le(&tail, eocd + 12) as usize;
    let cd_offset = read_u32_le(&tail, eocd + 16) as u64;

    f.seek(SeekFrom::Start(cd_offset)).map_err(|e| e.to_string())?;
    let mut cd = vec![0u8; cd_size];
    f.read_exact(&mut cd).map_err(|e| e.to_string())?;

    let mut out = HashMap::new();
    let mut pos = 0usize;
    for _ in 0..cd_entries {
        if pos + 46 > cd.len() || read_u32_le(&cd, pos) != ZIP_CD_SIG {
            return Err("corrupt central directory in .npz archive".into());
        }
        let method = read_u16_le(&cd, pos + 10);
        let comp_size = read_u32_le(&cd, pos + 20) as usize;
        let uncomp_size = read_u32_le(&cd, pos + 24) as usize;
        let name_len = read_u16_le(&cd, pos + 28) as usize;
        let extra_len = read_u16_le(&cd, pos + 30) as usize;
        let comment_len = read_u16_le(&cd, pos + 32) as usize;
        let local_off = read_u32_le(&cd, pos + 42) as u64;
        let name = String::from_utf8_lossy(&cd[pos + 46..pos + 46 + name_len]).to_string();
        pos += 46 + name_len + extra_len + comment_len;

        if !wanted.iter().any(|w| *w == name) {
            continue;
        }
        if method != 0 {
            return Err(format!(
                "npz entry '{name}' uses compression method {method}; re-save with numpy.savez (uncompressed)"
            ));
        }
        if comp_size != uncomp_size {
            return Err(format!("npz entry '{name}' size mismatch"));
        }
        f.seek(SeekFrom::Start(local_off)).map_err(|e| e.to_string())?;
        let mut lhdr = [0u8; 30];
        f.read_exact(&mut lhdr).map_err(|e| e.to_string())?;
        if read_u32_le(&lhdr, 0) != ZIP_LOCAL_SIG {
            return Err(format!("invalid local header for '{name}'"));
        }
        let l_name_len = read_u16_le(&lhdr, 26) as u64;
        let l_extra_len = read_u16_le(&lhdr, 28) as u64;
        f.seek(SeekFrom::Start(local_off + 30 + l_name_len + l_extra_len))
            .map_err(|e| e.to_string())?;
        let mut data = vec![0u8; uncomp_size];
        f.read_exact(&mut data).map_err(|e| e.to_string())?;
        out.insert(name, data);
    }
    Ok(out)
}

fn parse_npy_string_1d(bytes: &[u8]) -> Result<Vec<String>, String> {
    let hdr = parse_npy_header(bytes)?;
    if hdr.shape.len() != 1 {
        return Err(format!("expected 1D track_ids array, got {:?}", hdr.shape));
    }
    let n = hdr.shape[0];
    let payload = &bytes[hdr.data_offset..];
    if let Some(rest) = hdr.descr.strip_prefix("<U") {
        let chars: usize = rest
            .parse()
            .map_err(|e| format!("invalid <U width '{}': {e}", hdr.descr))?;
        let stride = chars * 4;
        if payload.len() < n * stride {
            return Err("truncated <U track_ids payload".into());
        }
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let slice = &payload[i * stride..(i + 1) * stride];
            let mut s = String::with_capacity(chars);
            for c in 0..chars {
                let cp = u32::from_le_bytes([
                    slice[c * 4],
                    slice[c * 4 + 1],
                    slice[c * 4 + 2],
                    slice[c * 4 + 3],
                ]);
                if cp == 0 {
                    break;
                }
                if let Some(ch) = char::from_u32(cp) {
                    s.push(ch);
                }
            }
            out.push(s);
        }
        Ok(out)
    } else if let Some(rest) = hdr.descr.strip_prefix("|S") {
        let width: usize = rest
            .parse()
            .map_err(|e| format!("invalid |S width '{}': {e}", hdr.descr))?;
        if payload.len() < n * width {
            return Err("truncated |S track_ids payload".into());
        }
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let slice = &payload[i * width..(i + 1) * width];
            let end = slice.iter().position(|&b| b == 0).unwrap_or(width);
            out.push(String::from_utf8_lossy(&slice[..end]).into_owned());
        }
        Ok(out)
    } else {
        Err(format!("unsupported track_ids dtype: {}", hdr.descr))
    }
}

fn parse_npy_f32_2d(bytes: &[u8]) -> Result<(usize, usize, Vec<f32>), String> {
    let hdr = parse_npy_header(bytes)?;
    if hdr.fortran_order {
        return Err("Fortran-order .npy arrays are not supported".into());
    }
    if hdr.descr != "<f4" && hdr.descr != "f4" {
        return Err(format!("expected <f4 vectors dtype, got {}", hdr.descr));
    }
    if hdr.shape.len() != 2 {
        return Err(format!("expected 2D vectors array, got {:?}", hdr.shape));
    }
    let (rows, cols) = (hdr.shape[0], hdr.shape[1]);
    let payload = &bytes[hdr.data_offset..];
    let need = rows * cols * 4;
    if payload.len() < need {
        return Err("truncated <f4 payload".into());
    }
    let mut vals = Vec::with_capacity(rows * cols);
    for chunk in payload[..need].chunks_exact(4) {
        vals.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok((rows, cols, vals))
}

/// Projects a single embedding row (`256`-D or `512`-D) into a unit-normalized `256`-D vector.
/// When `proj_mat` is supplied (`(out_rows, in_cols)` with `out_rows >= 256`), computes the top-256
/// rows of `proj_mat * raw`; otherwise folds `512 -> 256` with a deterministic paired-sign orthogonal
/// projection.
fn project_to_256(raw: &[f32], proj_mat: Option<&(usize, usize, Vec<f32>)>) -> Option<[f32; MDVC_DIM]> {
    let mut out = [0.0f32; MDVC_DIM];
    if let Some((prows, pcols, pdata)) = proj_mat {
        if *pcols == raw.len() && *prows >= MDVC_DIM {
            for r in 0..MDVC_DIM {
                let row = &pdata[r * *pcols..(r + 1) * *pcols];
                let mut acc = 0.0f32;
                for c in 0..*pcols {
                    acc += row[c] * raw[c];
                }
                out[r] = acc;
            }
            return normalize_256(&mut out).then_some(out);
        }
    }
    if raw.len() == MDVC_DIM {
        out.copy_from_slice(raw);
        return normalize_256(&mut out).then_some(out);
    }
    if raw.len() == MDVC_DIM * 2 {
        let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        for i in 0..MDVC_DIM {
            let sign = if (i & 1) == 0 { 1.0f32 } else { -1.0f32 };
            out[i] = (raw[i] + sign * raw[i + MDVC_DIM]) * inv_sqrt2;
        }
        return normalize_256(&mut out).then_some(out);
    }
    None
}

/// Summary returned after building `vectors_v1.bin` from `.npz`.
#[derive(Debug, Clone)]
pub struct SidecarBuildReport {
    pub header: MdvcHeader,
    pub input_rows: usize,
    pub unique_tracks: usize,
    pub skipped_rows: usize,
}

/// Builds a `MDVC` v1 sidecar file at `out_path` from an uncompressed `.npz` archive and optional
/// `.npy` projection matrix.
pub fn build_sidecar_from_npz(
    npz_path: &Path,
    proj_npy_path: Option<&Path>,
    out_path: &Path,
    ivf_k: usize,
) -> Result<SidecarBuildReport, String> {
    let entries = read_npz_stored_entries(npz_path, &["track_ids.npy", "vectors.npy"])?;
    let ids_bytes = entries
        .get("track_ids.npy")
        .ok_or("npz archive missing track_ids.npy")?;
    let vec_bytes = entries
        .get("vectors.npy")
        .ok_or("npz archive missing vectors.npy")?;

    let track_ids = parse_npy_string_1d(ids_bytes)?;
    let (rows, cols, vec_flat) = parse_npy_f32_2d(vec_bytes)?;
    if track_ids.len() != rows {
        return Err(format!(
            "track_ids length ({}) != vectors rows ({rows})",
            track_ids.len()
        ));
    }
    if cols != MDVC_DIM && cols != MDVC_DIM * 2 {
        return Err(format!(
            "unsupported embedding dim {cols} (expected 256 or 512)"
        ));
    }

    let proj_mat = if let Some(pp) = proj_npy_path {
        let raw = std::fs::read(pp).map_err(|e| format!("read proj {}: {e}", pp.display()))?;
        let parsed = parse_npy_f32_2d(&raw)?;
        Some((parsed, raw))
    } else {
        None
    };

    let mut enc_hasher = blake3::Hasher::new();
    enc_hasher.update(b"mdvc_v1_clap_sidecar");
    enc_hasher.update(&(cols as u32).to_le_bytes());
    if let Some((_, ref proj_raw)) = proj_mat {
        enc_hasher.update(proj_raw);
    }
    let encoder_id: [u8; 32] = *enc_hasher.finalize().as_bytes();

    // Group rows by deterministic 128-bit track_id hash while preserving first-seen slot order.
    let mut order: Vec<[u8; 16]> = Vec::new();
    let mut grouped: HashMap<[u8; 16], Vec<[f32; MDVC_DIM]>> = HashMap::new();
    let mut skipped_rows = 0usize;
    let proj_ref = proj_mat.as_ref().map(|(p, _)| p);

    for i in 0..rows {
        let tid = track_ids[i].trim();
        if tid.is_empty() {
            skipped_rows += 1;
            continue;
        }
        let slice = &vec_flat[i * cols..(i + 1) * cols];
        let Some(v256) = project_to_256(slice, proj_ref) else {
            skipped_rows += 1;
            continue;
        };
        let key = track_id_blake3_128(tid);
        if !grouped.contains_key(&key) {
            order.push(key);
        }
        grouped.entry(key).or_default().push(v256);
    }

    let tracks: Vec<([u8; 16], Vec<[f32; MDVC_DIM]>)> = order
        .into_iter()
        .filter_map(|k| grouped.remove(&k).map(|vs| (k, vs)))
        .collect();
    let unique_tracks = tracks.len();
    let effective_ivf_k = ivf_k.max(1).min(unique_tracks.max(1));
    let header = MdvcBuilder::build_to_file(out_path, encoder_id, effective_ivf_k, &tracks)?;

    Ok(SidecarBuildReport {
        header,
        input_rows: rows,
        unique_tracks,
        skipped_rows,
    })
}

/// CLI entry point for `music-deck --build-sidecar --npz <in> --out <out> [--proj <p>] [--ivf-k <k>]`.
pub fn run_cli(args: &[String]) -> i32 {
    let mut npz: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut proj: Option<PathBuf> = None;
    let mut ivf_k: usize = 256;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--npz" if i + 1 < args.len() => {
                npz = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--out" if i + 1 < args.len() => {
                out = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--proj" if i + 1 < args.len() => {
                proj = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--ivf-k" if i + 1 < args.len() => {
                ivf_k = args[i + 1].parse().unwrap_or(256);
                i += 2;
            }
            _ => i += 1,
        }
    }

    let (Some(npz_path), Some(out_path)) = (npz, out) else {
        eprintln!(
            "Usage: music-deck --build-sidecar --npz <embeddings.npz> --out <vectors_v1.bin> [--proj <codec_proj.npy>] [--ivf-k 256]"
        );
        return 2;
    };

    match build_sidecar_from_npz(&npz_path, proj.as_deref(), &out_path, ivf_k) {
        Ok(rep) => {
            println!(
                "Built MDVC v1 sidecar: {} ({} input rows -> {} unique tracks / {} slots, {} vecs, ivf_k={}, skipped={})",
                out_path.display(),
                rep.input_rows,
                rep.unique_tracks,
                rep.header.num_slots,
                rep.header.num_vecs,
                rep.header.ivf_k,
                rep.skipped_rows
            );
            0
        }
        Err(e) => {
            eprintln!("build-sidecar failed: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::vector_sidecar::MdvcIndex;

    fn make_npy_v1(descr: &str, shape: &str, payload: &[u8]) -> Vec<u8> {
        let mut dict = format!("{{'descr': '{descr}', 'fortran_order': False, 'shape': {shape}, }}");
        while (10 + dict.len() + 1) % 64 != 0 {
            dict.push(' ');
        }
        dict.push('\n');
        let mut out = Vec::with_capacity(10 + dict.len() + payload.len());
        out.extend_from_slice(b"\x93NUMPY");
        out.push(1);
        out.push(0);
        out.extend_from_slice(&(dict.len() as u16).to_le_bytes());
        out.extend_from_slice(dict.as_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn write_stored_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let safe = crate::paths::assert_writable(&path.to_string_lossy()).expect("writable temp zip");
        let mut buf: Vec<u8> = Vec::new();
        let mut cd: Vec<u8> = Vec::new();
        for &(name, data) in entries {
            let local_off = buf.len() as u32;
            let nbytes = name.as_bytes();
            let sz = data.len() as u32;
            // Local file header
            buf.extend_from_slice(&ZIP_LOCAL_SIG.to_le_bytes());
            buf.extend_from_slice(&20u16.to_le_bytes()); // version
            buf.extend_from_slice(&0u16.to_le_bytes()); // flags
            buf.extend_from_slice(&0u16.to_le_bytes()); // method = STORED
            buf.extend_from_slice(&0u16.to_le_bytes()); // time
            buf.extend_from_slice(&0u16.to_le_bytes()); // date
            buf.extend_from_slice(&0u32.to_le_bytes()); // crc (unchecked by reader)
            buf.extend_from_slice(&sz.to_le_bytes());
            buf.extend_from_slice(&sz.to_le_bytes());
            buf.extend_from_slice(&(nbytes.len() as u16).to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
            buf.extend_from_slice(nbytes);
            buf.extend_from_slice(data);

            // Central directory header
            cd.extend_from_slice(&ZIP_CD_SIG.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&sz.to_le_bytes());
            cd.extend_from_slice(&sz.to_le_bytes());
            cd.extend_from_slice(&(nbytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(nbytes);
        }
        let cd_off = buf.len() as u32;
        let cd_sz = cd.len() as u32;
        buf.extend_from_slice(&cd);
        // EOCD
        buf.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        buf.extend_from_slice(&cd_sz.to_le_bytes());
        buf.extend_from_slice(&cd_off.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        std::fs::write(&safe, &buf).expect("write temp npz");
    }

    #[test]
    fn build_sidecar_from_npz_512d_round_trip() {
        let dir = std::env::temp_dir().join(format!("music_deck_sb_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let npz_path = dir.join("clap_raw.npz");
        let out_path = dir.join("vectors_v1.bin");

        let n = 12usize;
        let char_w = 16usize;
        let mut id_bytes = vec![0u8; n * char_w * 4];
        let mut vec_bytes = Vec::with_capacity(n * 512 * 4);
        for i in 0..n {
            let tid = format!("trk_{i:02}");
            for (ci, ch) in tid.chars().enumerate() {
                let off = (i * char_w + ci) * 4;
                id_bytes[off..off + 4].copy_from_slice(&(ch as u32).to_le_bytes());
            }
            for d in 0..512usize {
                let v = if d == i * 4 { 1.0f32 } else { 0.01f32 * ((i + d) % 7) as f32 };
                vec_bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        let ids_npy = make_npy_v1("<U16", &format!("({n},)"), &id_bytes);
        let vecs_npy = make_npy_v1("<f4", &format!("({n}, 512)"), &vec_bytes);
        write_stored_zip(&npz_path, &[("track_ids.npy", &ids_npy), ("vectors.npy", &vecs_npy)]);

        let rep = build_sidecar_from_npz(&npz_path, None, &out_path, 4).expect("build sidecar");
        assert_eq!(rep.unique_tracks, n);
        assert_eq!(rep.header.num_slots as usize, n);
        assert_eq!(rep.skipped_rows, 0);

        let idx = MdvcIndex::open(&out_path).expect("reopen sidecar");
        assert_eq!(idx.header().num_slots as usize, n);
        let q = idx.read_slot_anchor_vector(3).unwrap().unwrap();
        let res = idx.search(&q, 3, None, None, None).unwrap();
        assert!(!res.hits.is_empty());
        assert_eq!(res.hits[0].slot_id, 3, "exact self-retrieval must be top-1");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
