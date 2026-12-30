import { expect, test } from "bun:test";
import { findCited } from "../src/lib/loc";

const chunks = [
  { loc: "p.1", text: "" },
  { loc: "p.14", text: "" },
  { loc: "12:30", text: "[12:30] a [13:05] b" },
  { loc: "2:30", text: "" },
  { loc: "Intro to graphs", text: "" },
];

test("pages and times match exactly", () => {
  expect(findCited(chunks, "p.14")?.loc).toBe("p.14");
  expect(findCited(chunks, "p. 1")?.loc).toBe("p.1");
  expect(findCited(chunks, "p.140")).toBeUndefined();
  expect(findCited(chunks, "2:30")?.loc).toBe("2:30");
  expect(findCited(chunks, "13:05")?.loc).toBe("12:30");
  expect(findCited(chunks, "9:59")).toBeUndefined();
  expect(findCited(chunks, "Section 2, p.14")?.loc).toBe("p.14");
  expect(findCited(chunks, "p.14-15")?.loc).toBe("p.14");
  expect(findCited(chunks, "12:30–13:05")?.loc).toBe("12:30");
});

test("headings still match loosely", () => {
  expect(findCited(chunks, "graphs")?.loc).toBe("Intro to graphs");
});
