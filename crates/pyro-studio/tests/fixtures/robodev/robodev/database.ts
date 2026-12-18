/** Parity fixture schema: one CRUD table and one table the job writes to. */
import { defineDatabase, pgTable, text, timestamp, uuid } from "@robodev-ai/sdk";

export const notes = pgTable("notes", {
  id: uuid("id").primaryKey().defaultRandom(),
  text: text("text").notNull(),
  createdAt: timestamp("createdAt", { withTimezone: true }).defaultNow(),
});

export const jobRuns = pgTable("job_runs", {
  id: uuid("id").primaryKey().defaultRandom(),
  label: text("label").notNull(),
  createdAt: timestamp("createdAt", { withTimezone: true }).defaultNow(),
});

export default defineDatabase({
  name: "app",
  tables: { notes, jobRuns },
});
