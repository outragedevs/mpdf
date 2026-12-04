//! Counts the graphics-pipeline messages in a FreeRDP debug log, to see what the server sends:
//! surface-to-surface copies (scrolling by moving pixels), freshly encoded tiles, solid fills
//! and cache hits.

use std::collections::BTreeMap;

/// Largest log `gfx-log` reads.
pub const MAX_LOG_BYTES: u64 = 512 * 1024 * 1024;

/// The message names FreeRDP's rdpgfx channel logs at debug level, one per PDU kind. Only a
/// FreeRDP built with rdpgfx debugging writes them; the names `count` prints are these. The gdi
/// lines in [`GDI_MARKERS`] and [`GDI_SURFACE_COMMAND`] map onto these names; keep both lists in
/// step.
pub const PDU_NAMES: [&str; 6] = [
    "RecvSurfaceToSurfacePdu",
    "RecvWireToSurface1Pdu",
    "RecvWireToSurface2Pdu",
    "RecvSolidFillPdu",
    "RecvCacheToSurfacePdu",
    "RecvSurfaceToCachePdu",
];

/// What an ordinary FreeRDP 3 build (checked with 3.15 from Debian) writes instead, at TRACE for
/// `com.freerdp.gdi` and `com.freerdp.api`: the gdi function that applies each message. A new
/// bitmap goes through `gdi_SurfaceCommand`, which names its codec; progressive tiles arrive as
/// WireToSurface2, every other codec as WireToSurface1. SurfaceToCache leaves no line there.
/// Each marker maps to a name in [`PDU_NAMES`]; keep both lists in step. A build with rdpgfx
/// debugging writes these lines too, beside its `Recv…Pdu` lines, so they count only in a log
/// without any `Recv…Pdu` line.
const GDI_MARKERS: [(&str, &str); 3] = [
    ("[gdi_SurfaceToSurface]", "RecvSurfaceToSurfacePdu"),
    ("[gdi_SolidFill]", "RecvSolidFillPdu"),
    ("[gdi_CacheToSurface]", "RecvCacheToSurfacePdu"),
];

/// The gdi line of a new bitmap.
const GDI_SURFACE_COMMAND: &str = "[gdi_SurfaceCommand]:";
/// The codec that makes a new bitmap a WireToSurface2.
const PROGRESSIVE_CODEC: &str = "codec=RDPGFX_CODECID_CAPROGRESSIVE";

/// The PDU kind a `Recv…Pdu` line names; `None` for any other line.
fn recv_kind(line: &str) -> Option<&'static str> {
    PDU_NAMES.iter().find(|name| line.contains(*name)).copied()
}

/// The PDU kind a gdi line names; `None` for any other line.
fn gdi_kind(line: &str) -> Option<&'static str> {
    if let Some((_, name)) = GDI_MARKERS.iter().find(|(marker, _)| line.contains(marker)) {
        return Some(name);
    }
    if line.contains(GDI_SURFACE_COMMAND) {
        return Some(if line.contains(PROGRESSIVE_CODEC) { "RecvWireToSurface2Pdu" } else { "RecvWireToSurface1Pdu" });
    }
    None
}

/// How many lines name each PDU kind; every kind is listed, with 0 when it never appears. A log
/// with `Recv…Pdu` lines is counted by those alone: its gdi lines name the same messages again.
pub fn count(log: &str) -> BTreeMap<&'static str, u64> {
    let mut counts: BTreeMap<&'static str, u64> = PDU_NAMES.iter().map(|n| (*n, 0)).collect();
    let kind = if log.lines().any(|l| recv_kind(l).is_some()) { recv_kind } else { gdi_kind };
    for name in log.lines().filter_map(kind) {
        if let Some(n) = counts.get_mut(name) {
            *n = n.saturating_add(1);
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gfx_log_counts_each_pdu_kind() {
        let log = "\
[14:03:01:123] [4242:4243] [DEBUG][com.freerdp.channels.rdpgfx.client] - [rdpgfx_recv_surface_to_surface_pdu]: RecvSurfaceToSurfacePdu: surfaceIdSrc: 0 surfaceIdDest: 0 destPtsCount: 1
[14:03:01:124] [4242:4243] [DEBUG][com.freerdp.channels.rdpgfx.client] - [rdpgfx_recv_wire_to_surface_1_pdu]: RecvWireToSurface1Pdu: surfaceId: 0 codecId: AVC420 (0x000B) pixelFormat: 0x20 destRect: left: 0 top: 0 right: 64 bottom: 64
[14:03:01:125] [4242:4243] [DEBUG][com.freerdp.channels.rdpgfx.client] - [rdpgfx_recv_surface_to_surface_pdu]: RecvSurfaceToSurfacePdu: surfaceIdSrc: 0 surfaceIdDest: 0 destPtsCount: 1
";
        let counts = count(log);
        assert_eq!(counts.get("RecvSurfaceToSurfacePdu"), Some(&2));
        assert_eq!(counts.get("RecvWireToSurface1Pdu"), Some(&1));
        assert_eq!(counts.get("RecvWireToSurface2Pdu"), Some(&0));
        assert_eq!(counts.len(), 6);
    }

    #[test]
    fn a_build_with_pdu_debugging_is_counted_once_per_message() {
        // At TRACE such a build writes the `Recv…Pdu` line and the gdi line for each message.
        let log = "\
[14:03:01:123] [4242:4243] [DEBUG][com.freerdp.channels.rdpgfx.client] - [rdpgfx_recv_surface_to_surface_pdu]: RecvSurfaceToSurfacePdu: surfaceIdSrc: 0 surfaceIdDest: 0 destPtsCount: 1
[14:03:01:123] [4242:4243] [TRACE][com.freerdp.api] - [gdi_SurfaceToSurface]: IFCALLRESULT(context->UpdateSurfaceArea) == NULL
[14:03:01:124] [4242:4243] [DEBUG][com.freerdp.channels.rdpgfx.client] - [rdpgfx_recv_wire_to_surface_1_pdu]: RecvWireToSurface1Pdu: surfaceId: 0 codecId: ClearCodec (0x0008)
[14:03:01:124] [4242:4243] [TRACE][com.freerdp.gdi] - [gdi_SurfaceCommand]: surfaceId=0, codec=RDPGFX_CODECID_CLEARCODEC [8], contextId=0
[14:03:01:125] [4242:4243] [DEBUG][com.freerdp.channels.rdpgfx.client] - [rdpgfx_recv_solid_fill_pdu]: RecvSolidFillPdu: surfaceId: 0
[14:03:01:125] [4242:4243] [TRACE][com.freerdp.api] - [gdi_SolidFill]: IFCALLRESULT(context->UpdateSurfaceArea) == NULL
";
        let counts = count(log);
        assert_eq!(counts.get("RecvSurfaceToSurfacePdu"), Some(&1));
        assert_eq!(counts.get("RecvWireToSurface1Pdu"), Some(&1));
        assert_eq!(counts.get("RecvSolidFillPdu"), Some(&1));
    }

    #[test]
    fn gfx_log_counts_the_gdi_lines_of_a_build_without_pdu_debugging() {
        // FreeRDP 3.15 as Debian builds it: no `Recv…Pdu` lines, but the gdi layer names each
        // message it applies (at TRACE for `com.freerdp.gdi` and `com.freerdp.api`).
        let log = "\
[19:58:38:136] [2208355:0021b28c] [TRACE][com.freerdp.api] - [gdi_SurfaceToSurface]: IFCALLRESULT(context->UpdateSurfaceArea) == NULL
[19:58:05:557] [2208355:0021b28c] [TRACE][com.freerdp.gdi] - [gdi_SurfaceCommand]: surfaceId=0, codec=RDPGFX_CODECID_CLEARCODEC [8], contextId=0, format=PIXEL_FORMAT_BGRX32, left=0, top=1024, right=64, bottom=1080, width=64, height=56 length=35, data=0x7f3ae40ba5b4, extra=(nil)
[19:58:05:557] [2208355:0021b28c] [TRACE][com.freerdp.api] - [gdi_SurfaceCommand_ClearCodec]: IFCALLRESULT(context->UpdateSurfaceArea) == NULL
[19:58:05:600] [2208355:0021b28c] [TRACE][com.freerdp.gdi] - [gdi_SurfaceCommand]: surfaceId=0, codec=RDPGFX_CODECID_CAPROGRESSIVE [9], contextId=1, format=PIXEL_FORMAT_BGRX32, left=0, top=0, right=64, bottom=64, width=64, height=64 length=99, data=0x7f3ae40ba5b4, extra=(nil)
[19:58:05:557] [2208355:0021b28c] [TRACE][com.freerdp.api] - [gdi_CacheToSurface]: IFCALLRESULT(context->UpdateSurfaceArea) == NULL
[19:58:05:557] [2208355:0021b28c] [TRACE][com.freerdp.api] - [gdi_CacheToSurface]: IFCALLRESULT(context->UpdateSurfaceArea) == NULL
[19:58:05:572] [2208355:0021b28c] [TRACE][com.freerdp.api] - [gdi_SolidFill]: IFCALLRESULT(context->UpdateSurfaceArea) == NULL
";
        let counts = count(log);
        assert_eq!(counts.get("RecvSurfaceToSurfacePdu"), Some(&1));
        assert_eq!(counts.get("RecvWireToSurface1Pdu"), Some(&1), "the codec-specific line is not counted again");
        assert_eq!(counts.get("RecvWireToSurface2Pdu"), Some(&1), "progressive tiles come as WireToSurface2");
        assert_eq!(counts.get("RecvCacheToSurfacePdu"), Some(&2));
        assert_eq!(counts.get("RecvSolidFillPdu"), Some(&1));
        assert_eq!(counts.get("RecvSurfaceToCachePdu"), Some(&0));
    }
}
