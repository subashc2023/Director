import type { Org } from "./bindings/Org";

/** A team the account may run chats in, as menus list it. */
export interface UsableTeam {
  id: number;
  /** "Personal" for the account's own team, else "Org · Team". */
  label: string;
  /** "Personal" for the account's own team, else the team's own name. */
  name: string;
  /** The account owns or administers its org: it may change the team's keys and see its spend. */
  manages: boolean;
  personal: boolean;
}

/**
 * The teams account `me` may use, as the daemon decides it: the ones it is in, and every team of
 * an org it owns or administers. In `orgs` order, so the personal team comes first.
 */
export function usableTeams(orgs: Org[], me: number): UsableTeam[] {
  return orgs.flatMap((org) => {
    const manages = org.role !== "member";
    return org.teams
      .filter((team) => manages || team.members.includes(me))
      .map((team) => ({
        id: team.id,
        label: org.personal ? "Personal" : `${org.name} · ${team.name}`,
        name: org.personal ? "Personal" : team.name,
        manages,
        personal: org.personal,
      }));
  });
}
