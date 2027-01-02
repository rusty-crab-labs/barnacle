import { expect, test } from "vitest";

let attempts = 0;

test("passes", () => {
  expect(1).toBe(1);
});

test("fails once, then passes", () => {
  attempts += 1;
  expect(attempts).toBe(2);
});

test("always fails", () => {
  expect(1).toBe(2);
});
