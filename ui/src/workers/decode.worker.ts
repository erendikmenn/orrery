import { decodeFeedback, decodeFullPayload, decodeRun, decodeTrace } from "./decoders.ts";

/** Tokenizes, pretty-prints and prepares the row list off the main thread. */
const decoders = {
  run: decodeRun,
  payload: decodeFullPayload,
  trace: decodeTrace,
  feedback: decodeFeedback,
};

type Request = { id: number; kind: keyof typeof decoders; text: string };

const scope = globalThis as unknown as {
  onmessage: ((event: MessageEvent<Request>) => void) | null;
  postMessage: (message: unknown) => void;
};

scope.onmessage = ({ data }) => {
  try {
    scope.postMessage({ id: data.id, result: decoders[data.kind](data.text) });
  } catch (error) {
    scope.postMessage({ id: data.id, error: String(error) });
  }
};
