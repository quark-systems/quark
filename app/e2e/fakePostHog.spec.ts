import { expect, test } from "@playwright/test";
import { startFakePostHog, type FakePostHog } from "./fakePostHog";

const good = (event: string) => ({ event, properties: { token: "phc_test_key", distinct_id: "install-1" } });
const bad = (event: string) => ({ event, properties: { distinct_id: "install-1" } });

async function post(fake: FakePostHog, payload: unknown) {
  const res = await fetch(`${fake.url}/e/`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(payload),
  });
  expect(res.ok).toBe(true);
}

test("a single event, a top-level array and a batch object are all received", async () => {
  const fake = await startFakePostHog();
  try {
    await post(fake, good("single"));
    await post(fake, [good("array-one"), good("array-two")]);
    await post(fake, { api_key: "phc_test_key", batch: [good("batch-one")] });
    expect(fake.refused).toEqual([]);
    expect(fake.requests.map((r) => r.body).join("\n")).toContain('"event":"single"');
    expect(fake.requests.map((r) => r.body).join("\n")).toContain('"event":"array-two"');
    expect(fake.requests.map((r) => r.body).join("\n")).toContain('"event":"batch-one"');
  } finally {
    await fake.close();
  }
});

test("an array and a batch whose second event has no token are refused, and close() throws", async () => {
  const fake = await startFakePostHog();
  await post(fake, good("before"));
  await post(fake, [good("array-ok"), bad("array-bad")]);
  await post(fake, { api_key: "phc_test_key", batch: [good("batch-ok"), bad("batch-bad")] });
  expect(fake.refused).toHaveLength(2);
  // The refused requests are not recorded as received.
  expect(fake.requests.map((r) => r.body).join("\n")).toContain('"event":"before"');
  expect(fake.requests.map((r) => r.body).join("\n")).not.toContain("array-bad");
  expect(fake.requests.map((r) => r.body).join("\n")).not.toContain("batch-bad");
  await expect(fake.close()).rejects.toThrow("the fake host refused an event");
  // The server stopped all the same.
  await expect(fetch(`${fake.url}/e/`, { method: "POST", body: "{}" })).rejects.toThrow();
});
