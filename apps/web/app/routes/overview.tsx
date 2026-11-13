import { api } from "../api";
import type { Health } from "../bindings/Health";
import type { Route } from "./+types/overview";

export function clientLoader(): Promise<Health> {
  return api<Health>("/health");
}

export default function Overview({ loaderData }: Route.ComponentProps) {
  return (
    <>
      <h1>Overview</h1>
      <p>Connected to directord {loaderData.version}.</p>
    </>
  );
}
