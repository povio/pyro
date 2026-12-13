import { decodeMessage } from "./decode";
self.onmessage = async (e: MessageEvent<{ id: number; buf: ArrayBuffer }>) => {
  const d = await decodeMessage(e.data.buf);
  const transfer: Transferable[] = [];
  for (const t of d.tiles) {
    if (t.data) {
      // Raw tiles are views into the message buffer; give each its own transferable copy only if shared.
      if (t.data.byteLength !== t.data.buffer.byteLength) t.data = t.data.slice();
      transfer.push(t.data.buffer);
    }
    if (t.bmp) transfer.push(t.bmp);
  }
  (self as unknown as Worker).postMessage({ id: e.data.id, d }, transfer);
};
