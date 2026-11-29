// How the Herdr app's machines (`hc machine ls`) line up with agentferry's peers.
//
// The mapping, most exact first:
//   1. node id: the machine's own `agentferry status --json` (run there through herdr-core) gives its `node_id`; the
//      follower (or source) of this computer with that id is that machine. Exact, and survives renames.
//   2. name: when the machine's agentferry can't be asked (not installed, not running, offline), a peer whose label
//      matches the machine's host, its Herdr name or its ssh target's host, compared without case and without the
//      domain ("Luigis-MBP.localdomain" = "luigis-mbp").
// Peers that match no machine are listed apart ("not in Herdr").

/** "Luigis-MBP.localdomain" → "luigis-mbp"; "user@box:2222" → "box". */
export function hostKey(s) {
  if (!s) return "";
  let h = String(s).trim().toLowerCase();
  h = h.replace(/^[^@]*@/, "").replace(/:\d+$/, "");
  return h.split(".")[0];
}

/** The peers of this computer's status: its followers and its source, each with how it relates to this computer. */
export function peersOf(local) {
  if (!local) return [];
  const list = (local.followers ?? []).map((p) => ({ ...p, relation: "follower" }));
  if (local.host) list.push({ ...local.host, relation: "source" });
  return list;
}

/**
 * @param local    this computer's status (or null)
 * @param machines the app's machines: [{ name, host?, target?, state?, temporary? }]
 * @param remote   { [machineName]: status | null }: each machine's own status, when it could be asked
 * @returns { rows: [{ name, machine, peer, relation, matchedBy }], others: [peer] }
 *   relation: "follower" (follows this computer), "source" (this computer follows it), or null (not paired with it).
 */
export function mapMachines(local, machines, remote) {
  const peers = peersOf(local);
  const used = new Set();
  const rows = [];
  for (const m of machines) {
    if (m.temporary) continue;
    const own = remote?.[m.name] ?? null;
    let peer = null;
    let matchedBy = null;
    if (own?.node_id) {
      peer = peers.find((p) => p.id === own.node_id && !used.has(p.id)) ?? null;
      if (peer) matchedBy = "node id";
      // It says it follows this computer, which doesn't list it yet (a pairing still settling): trust it.
      if (!peer && local && own.host?.id === local.node_id) {
        peer = { id: own.node_id, label: own.label, connected: own.host.connected, relation: "follower", remote_auth: false, unlisted: true };
        matchedBy = "node id";
      }
    } else {
      const keys = new Set([hostKey(m.host), hostKey(m.name), hostKey(m.target)].filter(Boolean));
      peer = peers.find((p) => !used.has(p.id) && keys.has(hostKey(p.label))) ?? null;
      if (peer) matchedBy = "name";
    }
    if (peer) used.add(peer.id);
    rows.push({ name: m.name, machine: m, peer, relation: peer?.relation ?? null, matchedBy });
  }
  const others = peers.filter((p) => !used.has(p.id));
  return { rows, others };
}

/** The `agentferry follow <ticket>` ticket in what `agentferry pair` printed, or null. */
export function parseTicket(out) {
  const m = String(out ?? "").match(/agentferry follow (af1[a-z0-9]+)/);
  return m ? m[1] : null;
}
