//! Parsing of a remote SDP (`rtc_peer_connection.js`): the per-section limits.

use crate::support::network::Env;

/// `a=rtcp-fb` lines are bounded per section like every other per-section list (128), and the `*` ones are not multiplied
/// by the number of codecs without bound: an offer whose section has 2,000 star lines is still applied and answered; the
/// feedback type that came after the 128th entry is ignored, the one in front of them is kept.
#[test]
fn two_thousand_rtcp_fb_lines_in_a_section_are_capped_and_the_description_still_applies() {
    let env = Env::new("https://rtc.test/");
    env.eval(
        r#"globalThis.out = undefined;
        (async () => {
          const pc1 = new RTCPeerConnection(); pc1.addTransceiver('video'); pc1.addTransceiver('video');
          const offer = await pc1.createOffer();
          const parts = offer.sdp.split(/\r\n(?=m=)/);
          const junk = (n) => Array.from({ length: n }, (_, i) => 'a=rtcp-fb:* junk' + i).join('\r\n');
          const strip = (p) => p.split('\r\n').filter((l) => !l.startsWith('a=rtcp-fb:')).join('\r\n');
          // Section 1: `nack` after 2,000 junk lines; section 2: `nack` before them.
          const first = strip(parts[1]) + '\r\n' + junk(2000) + '\r\na=rtcp-fb:* nack';
          const second = strip(parts[2].replace(/\r\n$/, '')) + '\r\na=rtcp-fb:* nack\r\n' + junk(2000);
          const sdp = [parts[0], first, second].join('\r\n') + '\r\n';
          const pc2 = new RTCPeerConnection();
          await pc2.setRemoteDescription({ type: 'offer', sdp });
          const answer = await pc2.createAnswer();
          const sections = answer.sdp.split(/\r\n(?=m=)/).slice(1);
          globalThis.out = sections.map((s) => /a=rtcp-fb:\d+ nack\r?\n/.test(s + '\n')).join() + '|' + /junk/.test(answer.sdp);
        })().catch((e) => { globalThis.out = 'ERR ' + e.name + ' ' + e.message; });"#,
    );
    env.until("globalThis.out !== undefined");
    assert_eq!(env.eval("globalThis.out"), "false,true|false");
}

/// A normal offer keeps its feedback types through the answer.
#[test]
fn a_normal_offers_rtcp_fb_survive() {
    let env = Env::new("https://rtc.test/");
    env.eval(
        r#"globalThis.out = undefined;
        (async () => {
          const pc1 = new RTCPeerConnection(); pc1.addTransceiver('video');
          const offer = await pc1.createOffer();
          const pc2 = new RTCPeerConnection();
          await pc2.setRemoteDescription(offer);
          const answer = await pc2.createAnswer();
          globalThis.out = String(/a=rtcp-fb:\d+ nack\r?\n/.test(answer.sdp + '\n') && /a=rtcp-fb:\d+ nack pli/.test(answer.sdp));
        })().catch((e) => { globalThis.out = 'ERR ' + e.name + ' ' + e.message; });"#,
    );
    env.until("globalThis.out !== undefined");
    assert_eq!(env.eval("String(globalThis.out)"), "true");
}
