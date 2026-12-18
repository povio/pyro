/** GET /api/notes, POST /api/notes */
import { asc, defineApi, z } from "@robodev-ai/sdk";
import { notes } from "../database";

export const get = defineApi({
  handler: async ({ db }) => {
    const rows = await db.select().from(notes).orderBy(asc(notes.createdAt));
    return rows.map((row) => ({ id: row.id, text: row.text }));
  },
});

export const post = defineApi({
  body: z.object({ text: z.string().min(1).max(500) }),
  handler: async ({ db, body }) => {
    const [row] = await db.insert(notes).values({ text: body.text }).returning();
    return { status: 201, body: { id: row!.id, text: row!.text } };
  },
});
