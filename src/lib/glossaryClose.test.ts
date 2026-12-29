import assert from "node:assert/strict";
import test from "node:test";
import { finishGlossaryClose, receiveGlossaryClose } from "./glossaryClose.ts";

function panel() {
  const rows = [{ term: "draft", translation: "草稿" }];
  const calls: string[] = [];
  const actions = {
    save: async () => { calls.push("save"); },
    close: () => { rows.length = 0; calls.push("close"); },
    answer: async (id: number, proceed: boolean) => { calls.push(`answer ${id} ${proceed}`); },
  };
  return { rows, calls, actions };
}

test("cancelling close or quit keeps the glossary panel and its draft", async () => {
  for (const quit of [false, true]) {
    const { rows, calls, actions } = panel();
    await finishGlossaryClose({ id: 1, quit }, "cancel", actions);
    assert.deepEqual(calls, ["answer 1 false"]);
    assert.equal(rows[0].translation, "草稿");
  }
});

test("a failed glossary save returns the reason to the panel without approving exit", async () => {
  const { rows, calls, actions } = panel();
  actions.save = async () => { throw new Error("could not save settings: disk full"); };
  await assert.rejects(finishGlossaryClose({ id: 2, quit: true }, "save", actions), /disk full/);
  assert.deepEqual(calls, []);
  assert.equal(rows[0].term, "draft");
});

test("save finishes before approval and discard keeps the panel until all windows agree", async () => {
  const { calls, actions } = panel();
  await finishGlossaryClose({ id: 3, quit: false }, "save", actions);
  await finishGlossaryClose({ id: 4, quit: true }, "discard", actions);
  assert.deepEqual(calls, ["save", "answer 3 true", "answer 4 true"]);
  await finishGlossaryClose("panel", "discard", actions);
  assert.equal(calls.at(-1), "close");
});

test("the panel acknowledges each close request and ignores stale requests", async () => {
  const calls: string[] = [];
  for (const quit of [false, true]) {
    const question = { id: quit ? 2 : 1, quit };
    await receiveGlossaryClose(
      question,
      async (id) => {
        calls.push(`ack ${id}`);
        return id === 2;
      },
      (received) => {
        assert.deepEqual(received, question);
        calls.push(`ask ${received.id}`);
      },
    );
  }
  assert.deepEqual(calls, ["ack 1", "ack 2", "ask 2"]);
});
