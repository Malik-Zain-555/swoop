import test from "node:test";
import assert from "node:assert/strict";
import { collect } from "./collect.mjs";

const at = (d) => Date.parse(`${d}T10:00:00Z`);
const releases = (counter, exe = 0) => [
  { tag_name: "v1.0.0", assets: [{ name: "Swoop.exe", download_count: exe }, { name: "swoop-amd64.deb", download_count: 2 }, { name: "install.sh", download_count: 50 }] },
  { tag_name: "counter", assets: Object.entries(counter).map(([k, n]) => ({ name: `${k}.txt`, download_count: n })) },
];

test("only installers are downloads", () => {
  const s = collect(releases({}, 7), null, at("2026-12-14"));
  assert.deepEqual(s.downloads, { total: 9, systems: { windows: 7, macos: 0, linux: 2 } });
});

test("each period starts at zero again and the old one is kept", () => {
  // 2026-12-14 is a Monday.
  let s = collect(releases({ "day-windows": 5, "week-windows": 5, "month-windows": 5, "new-windows": 5 }), null, at("2026-12-14"));
  assert.equal(s.active.day.users, 5);
  s = collect(releases({ "day-windows": 9, "day-linux": 1, "week-windows": 6, "month-windows": 6, "new-windows": 6 }), s, at("2026-12-15"));
  assert.deepEqual([s.active.day.users, s.active.day.systems.linux, s.active.week.users, s.active.month.users, s.installs.total], [5, 1, 6, 6, 6]);
  assert.deepEqual(s.history.day, { "2026-12-14": 5, "2026-12-15": 5 });
  s = collect(releases({ "day-windows": 12, "day-linux": 1, "week-windows": 9, "month-windows": 6, "new-windows": 6 }), s, at("2026-12-21"));
  assert.deepEqual([s.active.day.users, s.active.week.users, s.active.month.users], [3, 3, 6]);
  s = collect(releases({ "day-windows": 14, "day-linux": 1, "week-windows": 9, "month-windows": 8, "new-windows": 6 }), s, at("2027-01-01"));
  assert.deepEqual([s.active.month.start, s.active.month.users], ["2027-01", 2]);
});

test("nothing is counted twice when it runs again", () => {
  const r = releases({ "day-macos": 3 });
  const s = collect(r, null, at("2026-12-14"));
  assert.deepEqual(collect(r, s, at("2026-12-14")), s);
});
