use comfy_table::{presets::UTF8_FULL_CONDENSED, Cell, Color, ContentArrangement, Table};
use indicatif::{ProgressBar, ProgressStyle};

use crate::catalog::CatalogEntry;
use crate::engine::{TorrentInspection, TransferSnapshot};
use crate::manifest::VerificationReport;

/// Format a byte count into human-readable IEC units (KiB, MiB, GiB, TiB).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes == 0 {
        return "0 B".to_string();
    }
    let mut val = bytes as f64;
    let mut unit_idx = 0;
    while val >= 1024.0 && unit_idx < UNITS.len() - 1 {
        val /= 1024.0;
        unit_idx += 1;
    }
    if unit_idx == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.2} {}", UNITS[unit_idx])
    }
}

/// Format a transfer speed in bytes/sec into human-readable units.
pub fn format_speed(bps: u64) -> String {
    format!("{}/s", format_bytes(bps))
}

/// Create a styled progress bar for OpenWeight model downloads.
pub fn create_download_bar(total_bytes: u64) -> ProgressBar {
    let pb = ProgressBar::new(total_bytes);
    pb.set_style(
        ProgressStyle::with_template(
            "{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {bytes}/{total_bytes} ({percent}%) {msg}",
        )
        .unwrap_or_else(|_| ProgressStyle::default_bar())
        .progress_chars("█▓▒░ "),
    );
    pb
}

/// Update an existing progress bar from a live `TransferSnapshot`.
pub fn update_download_bar(pb: &ProgressBar, snap: &TransferSnapshot) {
    if snap.total_bytes > 0 && pb.length() != Some(snap.total_bytes) {
        pb.set_length(snap.total_bytes);
    }
    pb.set_position(snap.progress_bytes);
    pb.set_message(format!(
        "↓ {}  ↑ {}  peers: {}/{}  [{}]",
        format_speed(snap.download_bps),
        format_speed(snap.upload_bps),
        snap.live_peers,
        snap.seen_peers,
        snap.state
    ));
}

/// Render OpenWeight catalog search results as a crisp terminal table.
pub fn render_catalog_table(entries: &[&CatalogEntry]) -> String {
    if entries.is_empty() {
        return "No matching OpenWeight models found.".to_string();
    }

    let mut table = Table::new();
    table
        .load_preset(UTF8_FULL_CONDENSED)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            Cell::new("ID").fg(Color::Cyan),
            Cell::new("Family").fg(Color::Cyan),
            Cell::new("Params").fg(Color::Cyan),
            Cell::new("Format").fg(Color::Cyan),
            Cell::new("Quant").fg(Color::Cyan),
            Cell::new("Size").fg(Color::Cyan),
            Cell::new("License").fg(Color::Cyan),
        ]);

    for e in entries {
        table.add_row(vec![
            Cell::new(&e.id),
            Cell::new(&e.family),
            Cell::new(&e.parameters),
            Cell::new(&e.format),
            Cell::new(&e.quantization),
            Cell::new(format_bytes(e.size_bytes)),
            Cell::new(&e.license),
        ]);
    }
    table.to_string()
}

/// Render detailed inspection output for a `.torrent` file.
pub fn render_torrent_inspection(info: &TorrentInspection) -> String {
    let mut out = String::new();
    out.push_str(&format!("Model Torrent : {}\n", info.name));
    out.push_str(&format!("InfoHash      : {}\n", info.infohash));
    out.push_str(&format!("Total Size    : {}\n", format_bytes(info.total_bytes)));
    out.push_str(&format!(
        "Piece Length  : {}\n",
        format_bytes(info.piece_length as u64)
    ));
    out.push_str(&format!("Trackers      : {}\n", info.trackers.len()));
    out.push_str(&format!("Magnet URI    : {}\n\n", info.magnet_uri));

    let mut table = Table::new();
    table
        .load_preset(UTF8_FULL_CONDENSED)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            Cell::new("#").fg(Color::Cyan),
            Cell::new("File").fg(Color::Cyan),
            Cell::new("Size").fg(Color::Cyan),
        ]);
    for (idx, f) in info.files.iter().enumerate() {
        table.add_row(vec![
            Cell::new(idx),
            Cell::new(&f.path),
            Cell::new(format_bytes(f.length)),
        ]);
    }
    out.push_str(&table.to_string());
    out
}

/// Render an OpenWeight SHA-256 verification report.
pub fn render_verification_report(report: &VerificationReport) -> String {
    let status = if report.is_ok() { "PASS" } else { "FAIL" };
    let mut out = format!(
        "Verification [{}] — {} ({}/{} files verified)\n",
        status, report.model_name, report.verified_files, report.total_files
    );
    if !report.missing_files.is_empty() {
        out.push_str("  Missing files:\n");
        for f in &report.missing_files {
            out.push_str(&format!("    - {f}\n"));
        }
    }
    if !report.mismatched_files.is_empty() {
        out.push_str("  Checksum/size mismatches:\n");
        for f in &report.mismatched_files {
            out.push_str(&format!("    - {f}\n"));
        }
    }
    if !report.invalid_headers.is_empty() {
        out.push_str("  Invalid OpenWeight headers:\n");
        for f in &report.invalid_headers {
            out.push_str(&format!("    - {f}\n"));
        }
    }
    if !report.unexpected_files.is_empty() {
        out.push_str("  Unexpected extra files:\n");
        for f in &report.unexpected_files {
            out.push_str(&format!("    - {f}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_bytes_human_readable() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.00 KiB");
        assert_eq!(format_bytes(1024 * 1024 * 5), "5.00 MiB");
        assert_eq!(format_bytes(4 * 1024 * 1024 * 1024), "4.00 GiB");
    }
}
