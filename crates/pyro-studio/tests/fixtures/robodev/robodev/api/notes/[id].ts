/** GET /api/notes/:id, DELETE /api/notes/:id */
import { defineApi, eq } from "@robodev-ai/sdk";
import { notes } from "../../database";

export const get = defineApi({
  handler: async ({ db, params }) => {
    const [row] = await db.select().from(notes).where(eq(notes.id, params.id!));
    if (!row) return { status: 404, body: { message: "Note not found" } };
    return { id: row.id, text: row.text };
  },
});

export const del = defineApi({
  handler: async ({ db, params }) => {
    await db.delete(notes).where(eq(notes.id, params.id!));
    return { status: 204, body: null };
  },
});
