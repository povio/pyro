Fixtures of tests/vpx.rs and src/video/vpx.rs (VP8 and VP9 through libvpx).

* `vp8.webm`, `vp9.mp4`: web-platform-tests `webcodecs/` (BSD-3-Clause, the WPT license): the ten-frame 320x240 clips of
  `videoDecoder-codec-specific.https.any.js`, whose chunk offsets the test lists.
* `vp80-*.ivf`, `vp90-*` to `vp93-*`, `*.md5`: libvpx's own decoder test vectors, unmodified, from
  https://storage.googleapis.com/downloads.webmproject.org/test_data/libvpx/ (listed in libvpx's `test/test_vectors.cc`),
  with the `.md5` files libvpx ships: one MD5 per frame of the decoder's I420 output (`vpxdec --i420`; 16-bit
  little-endian samples for 10 and 12-bit streams), cropped to the frame size. BSD-3-Clause, the libvpx license.
  `vp90-2-05-resize.ivf` and `vp90-2-21-resize_inter_*` change the frame size mid-stream (reference scaling);
  `vp91-2-04-*` are profile 1 (4:4:4, 4:2:2, 4:4:0), `vp92-*` profile 2 (10 and 12-bit 4:2:0), `vp93-*` profile 3.
