//! What the packet fuzz targets share.
use pyro_media::video::PacketConfig;

/// The most packets one input may carry and the most bytes it may decode, so one input cannot run for minutes.
const MAX_PACKETS: usize = 64;

/// Splits `data` into packets (u16 little-endian length, then the bytes; a short last packet is what is left) and decodes
/// them in order with `codec`'s decoder, the way WebCodecs' `VideoDecoder` does: a decoder that failed is replaced,
/// and `is_key` is asked of every packet. Results do not matter: the target only has to survive.
pub fn run_packets(codec: &str, mut data: &[u8]) {
    let Some(config) = PacketConfig::parse(codec, None) else { panic!("{codec} is not supported by this build") };
    let mut decoder = config.decoder().expect("decoder");
    for tag in 0..MAX_PACKETS as u64 {
        let Some((len, rest)) = data.split_first_chunk::<2>() else { break };
        let len = usize::from(u16::from_le_bytes(*len)).min(rest.len());
        let (packet, rest) = rest.split_at(len);
        data = rest;
        let _ = config.is_key(packet);
        if decoder.decode(packet, tag).is_err() {
            decoder = config.decoder().expect("decoder");
        }
    }
    let _ = decoder.flush();
}
