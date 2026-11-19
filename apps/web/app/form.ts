import { useState, type FormEvent } from "react";
import { errorText } from "./load";

/** A form's pending flag, its last error, and whether its last submit worked. */
export function useSubmit(run: (form: HTMLFormElement) => Promise<string | null>) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState(false);
  async function onSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget;
    setPending(true);
    setError(null);
    setDone(false);
    try {
      const refused = await run(form);
      setError(refused);
      setDone(refused === null);
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setPending(false);
    }
  }
  return { pending, error, done, onSubmit };
}

export function value(form: HTMLFormElement, name: string): string {
  const field = form.elements.namedItem(name);
  return field instanceof HTMLInputElement ? field.value : "";
}
