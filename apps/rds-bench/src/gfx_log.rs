//! Counts the graphics-pipeline messages in a FreeRDP debug log, to see what the server sends:
//! surface-to-surface copies (scrolling by moving pixels), freshly encoded tiles, solid fills
//! and cache hits.

use std::collections::BTreeMap;

/// Largest log `gfx-log` reads.
pub const MAX_LOG_BYTES: u64 = 512 * 1024 * 1024;

/// The message names FreeRDP's rdpgfx channel logs at debug level, one per PDU kind. They are
/// kept here alone: if a FreeRDP release spells them differently, this list is the one place to
/// change (checked against the first real trace of the trial).
pub const PDU_NAMES: [&str; 6] = [
    "RecvSurfaceToSurfacePdu",
    "RecvWireToSurface1Pdu",
    "RecvWireToSurface2Pdu",
    "RecvSolidFillPdu",
    "RecvCacheToSurfacePdu",
    "RecvSurfaceToCachePdu",
];

/// How many lines name each PDU kind; every kind is listed, with 0 when it never appears.
pub fn count(log: &str) -> BTreeMap<&'static str, u64> {
    let mut counts: BTreeMap<&'static str, u64> = PDU_NAMES.iter().map(|n| (*n, 0)).collect();
    for line in log.lines() {
        for name in PDU_NAMES {
            if line.contains(name)
                && let Some(n) = counts.get_mut(name)
            {
                *n = n.saturating_add(1);
            }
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
}
