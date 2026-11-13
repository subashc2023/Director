import { useEffect, useRef } from "react";
import { useFetcher } from "react-router";
import { api, ApiError } from "../api";
import type { NewProject } from "../bindings/NewProject";
import type { Project } from "../bindings/Project";
import { RouteError } from "../load";
import type { Route } from "./+types/projects";

export const handle = { title: "Projects" };

export function clientLoader(): Promise<Project[]> {
  return api<Project[]>("/projects");
}

/** Creates a project. A rejected name comes back as `error` for the form; anything else throws. */
export async function clientAction({ request }: Route.ClientActionArgs) {
  const name = (await request.formData()).get("name");
  const input: NewProject = { name: typeof name === "string" ? name : "" };
  try {
    await api<Project>("/projects", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(input),
    });
  } catch (error) {
    if (error instanceof ApiError && error.status === 400) return { error: error.message };
    throw error;
  }
  return { error: null };
}

export default function Projects({ loaderData }: Route.ComponentProps) {
  const fetcher = useFetcher<typeof clientAction>();
  const form = useRef<HTMLFormElement>(null);
  const created = fetcher.state === "idle" && fetcher.data?.error === null;
  useEffect(() => {
    if (created) form.current?.reset();
  }, [created]);

  return (
    <>
      <fetcher.Form method="post" ref={form} className="row">
        {/* maxLength mirrors NAME_MAX_CHARS in crates/directord/src/projects.rs */}
        <input name="name" aria-label="Project name" placeholder="New project" required maxLength={200} />
        <button type="submit" disabled={fetcher.state !== "idle"}>
          Create
        </button>
      </fetcher.Form>
      {fetcher.data?.error && (
        <p role="alert" className="error">
          {fetcher.data.error}
        </p>
      )}
      {loaderData.length === 0 ? (
        <p>No projects yet.</p>
      ) : (
        <ul className="list">
          {loaderData.map((project) => (
            <li key={project.id}>
              <span>{project.name}</span>
              <time dateTime={project.created_at}>
                {new Date(project.created_at).toLocaleString()}
              </time>
            </li>
          ))}
        </ul>
      )}
    </>
  );
}

export function ErrorBoundary({ error }: Route.ErrorBoundaryProps) {
  return <RouteError title="Projects" error={error} />;
}
