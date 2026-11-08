import { JsonTextError, parseJsonText, prettyJson } from "../../api/json-text.ts";

/** Why the text of a JSON field cannot be sent. Null when it can. */
export function jsonObjectError(text: string): string | null {
  try {
    if (parseJsonText(text).kind !== "object") {
      return "Must be a JSON object.";
    }
    return null;
  } catch (error) {
    if (error instanceof JsonTextError) {
      return error.message;
    }
    throw error;
  }
}

/** What an edit form starts from: indented, numbers as stored, nothing for an empty object. */
export function seedText(exact: string | null): string {
  if (exact === null || exact === "{}") {
    return "";
  }
  return prettyJson(exact);
}

/** The value of a form control. */
export const formText = (form: FormData, name: string): string =>
  String(form.get(name) ?? "").trim();

/** Which JSON fields have a problem, by their name. */
export function jsonErrors(form: FormData, names: readonly string[]): Record<string, string> {
  const errors: Record<string, string> = {};
  for (const name of names) {
    const text = formText(form, name);
    const error = text === "" ? null : jsonObjectError(text);
    if (error !== null) {
      errors[name] = error;
    }
  }
  return errors;
}
