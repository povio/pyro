CREATE TABLE "users" (
  "id" uuid PRIMARY KEY,
  "email" varchar(120) NOT NULL UNIQUE
);

CREATE TABLE "invoices" (
  "id" uuid PRIMARY KEY,
  "user_id" uuid NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
  "total" numeric(10,2) NOT NULL DEFAULT 0,
  "paid_at" timestamptz
);

ALTER TABLE "accounts" ADD COLUMN "plan" text NOT NULL DEFAULT 'free';
ALTER TABLE "accounts" ADD COLUMN "flags" jsonb NOT NULL;
ALTER TABLE "accounts" DROP COLUMN "legacy";
ALTER TABLE "accounts" ALTER COLUMN "seats" TYPE bigint;
ALTER TABLE "accounts" ALTER COLUMN "seats" SET NOT NULL;
DROP TABLE "old_things";
