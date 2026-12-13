// node --test stats
import { DatabaseSync } from "node:sqlite";
import { readFileSync } from "node:fs";
import test from "node:test";
import assert from "node:assert/strict";
import worker from "./worker.js";

/** As much of D1 as the worker uses. */
function database() {
  const db = new DatabaseSync(":memory:");
  db.exec(readFileSync(new URL("./schema.sql", import.meta.url), "utf8"));
  const prepare = (sql) => {
    const s = db.prepare(sql);
    let a = {};
    const me = { bind: (...v) => ((a = Object.fromEntries(v.map((x, i) => ["?" + (i + 1), x]))), me), first: async () => s.get(a) ?? null, all: async () => ({ results: s.all(a) }), run: () => s.run(a) };
    return me;
  };
  return { prepare, batch: async (all) => all.map((s) => s.run()) };
}
const at = Date.parse("2026-12-13T12:00:00Z");
const call = (env, path, method = "GET", now = at) => worker.fetch(new Request("https://x" + path, { method }), env, null, now);

test("users are counted for each period", async () => {
  const env = { DB: database() };
  const ping = (q, now) => call(env, "/ping?" + q, "POST", now);
  assert.equal((await ping("v=0.4.0&os=windows&week=1&month=1&new=1")).status, 204);
  await ping("v=0.4.0&os=linux&week=1&month=1&new=1");
  await ping("v=0.4.0&os=windows&week=1&month=0&new=0", at + 864e5); // Monday
  const s = await (await call(env, "/stats.json")).json();
  assert.deepEqual([s.today, s.this_week, s.this_month, s.installs], [2, 2, 2, 2]);
  assert.deepEqual(s.systems_this_month, { linux: 1, windows: 1 });
  const next = await (await call(env, "/stats.json", "GET", at + 864e5)).json();
  assert.deepEqual([next.today, next.this_week, next.this_month], [1, 1, 2]);
  assert.equal((await (await call(env, "/badge.json")).json()).message, "2");
  assert.match(await (await call(env, "/")).text(), /This month<\/dt><dd>2/);
});

test("nonsense is refused", async () => {
  const env = { DB: database() };
  for (const q of ["", "v=1&os=windows", "v=1.0.0&os=<script>", "v=1.0.0';--&os=linux"]) assert.equal((await call(env, "/ping?" + q, "POST")).status, 400);
  assert.equal((await call(env, "/ping?v=1.0.0&os=linux")).status, 405);
  assert.equal((await (await call(env, "/stats.json")).json()).today, 0);
});
