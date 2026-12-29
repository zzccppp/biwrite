export interface GlossaryQuestion {
  id: number;
  quit: boolean;
}

export type GlossaryChoice = "save" | "discard" | "cancel";

/** A retry may have transferred this question to a native dialog. */
export async function receiveGlossaryClose(
  question: GlossaryQuestion,
  acknowledge: (id: number) => Promise<boolean>,
  ask: (question: GlossaryQuestion) => void,
): Promise<void> {
  if (await acknowledge(question.id)) ask(question);
}

/** A window or app close can still be cancelled by another prompt. Keep the
 * panel mounted until the window actually goes away. A failed save throws
 * back to the panel before any approval is sent. */
export async function finishGlossaryClose(
  request: "panel" | GlossaryQuestion,
  choice: GlossaryChoice,
  actions: {
    save(): Promise<void>;
    close(): void;
    answer(id: number, proceed: boolean): Promise<void>;
  },
): Promise<void> {
  if (choice === "save") await actions.save();
  if (request === "panel") {
    if (choice !== "cancel") actions.close();
  } else {
    await actions.answer(request.id, choice !== "cancel");
  }
}
