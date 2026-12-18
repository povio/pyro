CREATE TABLE "users" (
  "id" text PRIMARY KEY,
  "email" text(120) NOT NULL UNIQUE
);

CREATE TABLE "invoices" (
  "id" text PRIMARY KEY,
  "user_id" text NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
  "total" numeric(10,2) NOT NULL DEFAULT 0,
  "paid_at" text
);

ALTER TABLE "accounts" ADD COLUMN "plan" text NOT NULL DEFAULT 'free';
ALTER TABLE "accounts" ADD COLUMN "flags" text NOT NULL;
ALTER TABLE "accounts" DROP COLUMN "legacy";
-- SQLite cannot alter column seats in place: recreate accounts and copy the rows.
DROP TABLE "old_things";
