#!/usr/bin/env python3
"""The shipped list of pipelines (crates/larp-game/src/hot_pipelines) made anew from play logs.

  py -3 -I tools/shipped_pipelines.py --table creations.tsv --logs DIR [DIR ...] [--own DIR ...]
      [--list FILE] [--base-s 300] [--next-s 1000] [--check DIR] [--write]

docs/shipped-pipelines.md has the steps. --table is what the test `the_creations_as_a_table` writes: every pipeline the
title creates, with its programs. --logs are folders with log zips or play*.log files at any depth: they are read in
memory, nothing is unpacked, and nothing of whose they are is printed or written. --own are pipeline caches of our own
PCs (drawn-pipelines.txt, dispatched-pipelines.txt, quad-pipelines.txt).

Kinds g and c of the present list stay as they are (what our own PCs draw and dispatch, kept in memory once made).
The others are written anew:
  q  the pipelines whose fading variant players waited for, added to those listed
  b  the base set: held for at a first start and let go once made. One pipeline a program is enough: the driver keeps
     the compiled program, another pipeline of it takes a millisecond
  l  a pipeline the title makes another of, in another state, only when it first draws it, and what changes: the layer
     makes that one from this. A key alone is no help for what the title creates in play, so --first says how many of
     the table's lines, which are in the order created, a first session creates before its world
  n  what comes after what the title is held for, in order

The layer holds the title for more than is listed: all that is not a material of the world (interface, video, passes
over the picture, compute, people, depth and shadow passes) and every material of half a second or more, which it tells
by the programs' names and size (`Pending::base_place`). `held_by_rule` says the same here, for the counts and for n.

A program's place is by the players whose draws waited for it. The logs name only waits of a quarter of a second or
more, so the players of its material file and of its technique count for one that is not named, less the more programs
those have. --check ranks on --logs and says how much of the waits in another folder's logs each length covers.
"""
import argparse, collections as C, concurrent.futures as cf, glob, os, re, sys, zipfile

ANSI = re.compile(rb"\x1b\[[0-9;]*m")
WAITED = re.compile(r"waited for its pipeline in play")
PROGRAM = re.compile(r"(\w+) ([0-9a-f]{16})")
KEY = re.compile(r"\b[0-9a-f]{32}\b")
# What the logs cannot name, each shorter than the shortest wait they say: a material's passes beside its colour.
PASSES = re.compile(
    r"Shadow|LinearDepth|PositionOnly|ReZ|[Pp]repass|Mask|Transmission|VBuffer|Puddle|Trail|Foliage|Grass|Terrain|Glass|Water|Ocean")
# Forms of those few need: left to their place by the players.
SELDOM = re.compile(r"Fire|Spatter|_Decals")
# As in make.rs: HEAVY_MS, `family_of`.
HEAVY_S = 0.5
PEOPLE = re.compile(r"Ped|Hair|Smh|Eye|Cloth|Studio")
PASS = re.compile(r"Shadow|Cascade|LinearDepth|PositionOnly|Prepass|EntityMask|VBuffer|MotionBlur|Transmission|Stencil"
                  r"|Resolve|Imposter|OctaSLOD|Portal|Minimap|Interior|FogColor|Highlight|^ps_sky")
INTERFACE = re.compile(r"[FV](?!S_)[A-Z]|sga_")
VIDEO = re.compile(r"Bink|Footage|TurbulentDisplace|Mosaic")
# Biases of the sun's shadows: the title creates the whole set of a quality level when it is set.
BIAS = {87, 88}


def logs_of(folders):
    for d in folders:
        for p in glob.glob(os.path.join(d, "**", "*"), recursive=True):
            if p.endswith(".zip") or re.fullmatch(r"play[\w.-]*\.log", os.path.basename(p)):
                yield p.replace("\\", "/")


def waits_of(path):
    """(who, first start, [(ms, programs, compute)], keys of fading variants asked for) for each log of `path`."""
    parts = path.split("/")
    m = re.match(r"lumegx-([0-9a-f]{8})", parts[-1])
    who = next((x[:8] for x in parts if re.fullmatch("[0-9a-f]{32}", x)), None) or (m and m[1]) or path
    out = []
    def read(raw):
        first, waits, fading = False, [], set()
        for l in ANSI.sub(b"", raw).decode("utf8", "replace").splitlines():
            if "creations in earlier runs are queued" in l:
                first = bool(re.search(r"\blisted=0\b", l))
            elif WAITED.search(l) and (ms := re.search(r"\bms=(\d+)", l)) and "shaders=" in l:
                programs = tuple(h for _, h in PROGRAM.findall(l[l.find("shaders="):]))
                if "variant=true" in l:
                    fading.update(KEY.findall(l))
                else:
                    waits.append((int(ms[1]), programs, "compute=true" in l))
            elif "a fading object's variant is made" in l:
                fading.update(KEY.findall(l))
        if waits or fading:
            out.append((who, first, waits, fading))
    try:
        if path.endswith(".zip"):
            with zipfile.ZipFile(path) as z:
                for i in z.infolist():
                    name = os.path.basename(i.filename)
                    if re.fullmatch(r"play[\w.-]*\.log", name) and i.file_size < 300 << 20:
                        read(z.read(i))
        else:
            with open(path, "rb") as f:
                read(f.read())
    except (OSError, zipfile.BadZipFile, RuntimeError):
        pass
    return out


def all_waits(folders):
    paths = sorted(set(logs_of(folders)))
    with cf.ProcessPoolExecutor() as ex:
        found = [s for r in ex.map(waits_of, paths, chunksize=4) for s in r]
    # The same log sent twice counts once.
    seen = {}
    for s in found:
        seen.setdefault((s[0], tuple(s[2]), frozenset(s[3])), s)
    print(f"{len(paths)} files, {len(seen)} sessions with waits, {len({s[0] for s in seen.values()})} players")
    return list(seen.values())


class Table:
    def __init__(self, path):
        self.base, self.stage, self.bytes, self.name = {}, {}, {}, {}
        self.state = {}
        self.pairs, self.programs, self.order = C.defaultdict(list), {}, {}
        with open(path, encoding="utf8") as f:
            next(f)
            for i, l in enumerate(f):
                key, variant, state, shaders, size, names, leavable, _ = l.rstrip("\n").split("\t")
                hashes = []
                for (st, h), b, n in zip((s.split(":") for s in shaders.split()), size.split(), names.split()):
                    self.stage[h], self.bytes[h], self.name[h] = st, int(b), n
                    hashes.append(h)
                self.programs[key] = tuple(hashes)
                self.pairs[frozenset(hashes)].append(key)
                self.order[key] = i
                self.base[variant] = key
                if state != "-":
                    self.state[key] = state

    def seconds(self, h):
        """As `took::estimate` in larp-gpu: an RDNA1 card's driver alone on a core."""
        z = self.bytes[h] / 20_000
        st = self.stage[h]
        ms = 750 * z**1.64 if st in ("compute", "mesh") else 340 * z**2.18 if st == "pixel" else 0
        return max(5, ms) / 1000

    def family(self, h):
        return self.stage[h], re.sub(r"(_[0-9a-f]{8})?_Wrapped$", "", self.name[h])

    def group(self, key):
        """The family of a pipeline, as `family_of` in larp-gpu."""
        programs = self.programs[key]
        of = lambda *stages: next((self.name[h] for s in stages for h in programs if self.stage[h] == s), "")
        if of("compute"):
            return "Compute"
        mesh, name = of("mesh"), of("pixel", "vertex")
        if not mesh:
            return "Interface" if INTERFACE.match(name) else "Video" if VIDEO.search(name) else "Picture"
        if PEOPLE.search(mesh) or PEOPLE.search(name):
            return "People"
        return "Passes" if PASS.search(name or mesh) else "World"

    def held_by_rule(self, key):
        return self.group(key) != "World" or sum(map(self.seconds, self.programs[key])) >= HEAVY_S

    def late_forms(self, first):
        """What the title creates only in play from programs it had before, but for BIAS: key, the early one's key and
        what changes."""
        before, out = C.defaultdict(list), []
        for key, i in self.order.items():
            if key not in self.state:
                continue
            fields, inputs = self.state[key].split(";")
            fields = fields.split(",")
            kin = before[self.programs[key], inputs]
            if i < first:
                kin.append((key, fields))
            elif kin:
                diffs = [(k, [(n, b) for n, (a, b) in enumerate(zip(f, fields)) if a != b]) for k, f in kin]
                if not any({n for n, _ in d} <= BIAS for _, d in diffs):
                    out.append((key, *min(diffs, key=lambda x: len(x[1]))))
        return out

    def file(self, h):
        m = re.search(r"_([0-9a-f]{8})_Wrapped$", self.name[h])
        return m[1] if m else None


def rank(t, sessions, held):
    """The mesh and pixel programs not of `held`, the most needed first, and the players of each."""
    who = C.defaultdict(set)
    for player, _, waits, _ in sessions:
        for _, programs, compute in waits:
            if not compute:
                for h in programs:
                    if h in t.stage:
                        who[h].add(player)
    open_ = [h for h in t.stage if t.stage[h] in ("mesh", "pixel") and h not in held]
    # From the narrowest group to the widest; a wide one's rate stands in where a narrow one is small.
    groups = [lambda h: (t.family(h), t.file(h)), t.file, t.family, lambda h: t.stage[h]]
    sums = []
    for g in groups:
        players, members = C.Counter(), C.Counter()
        for h in open_:
            players[g(h)] += len(who.get(h, ()))
            members[g(h)] += 1
        sums.append((g, players, members))
    def score(h):
        rate = 0
        for g, players, members in reversed(sums):
            rate = (players[g(h)] + 3 * rate) / (members[g(h)] + 3)
        return len(who.get(h, ())) + rate
    scores = {h: score(h) for h in open_}
    return sorted(open_, key=lambda h: (-scores[h], -t.seconds(h), h)), who


def covers(t, order, held, sessions):
    place = {h: i for i, h in enumerate(order)}
    spent, total = [], 0
    for h in order:
        total += t.seconds(h)
        spent.append(total)
    print("driver seconds more | share of the waited time covered: first starts, later ones")
    for s in (0, 30, 60, 90, 120, 180, 240, 300, 450, 600, 1000, 1500, 10_000):
        n = sum(x <= s for x in spent)
        row = []
        for first in (True, False):
            waits = [(ms, [h for h in p if h in t.stage]) for _, f, w, _ in sessions if f == first for ms, p, compute in w if not compute]
            every = sum(ms for ms, _ in waits) or 1
            row.append(100 * sum(ms for ms, p in waits if all(place.get(h, -1) < n for h in p)) / every)
        print(f"{s:6} {n:6} programs {row[0]:6.1f} {row[1]:6.1f}")


def one_for_each(t, wanted, held, waited, ahead):
    """A pipeline (of those created `ahead`) for each of the `wanted` programs, in their order: one waited for, else one whose other programs are
    listed too, else the first created."""
    of = C.defaultdict(list)
    want = set(wanted)
    for key, programs in t.programs.items():
        for h in programs if ahead(key) else ():
            if h in want:
                of[h].append(key)
    done, keys, near = set(), [], held | want
    for h in wanted:
        if h in done:
            continue
        def cost(key):
            programs = t.programs[key]
            new = sum(t.stage[x] in ("mesh", "pixel") and x not in near for x in programs)
            twice = sum(x in done for x in programs)
            return new, not frozenset(programs) in waited, twice, t.order[key]
        key = min(of[h], key=cost)
        keys.append(key)
        done.update(t.programs[key])
    return keys


def read_list(path):
    head, kinds = [], C.defaultdict(list)
    with open(path, encoding="utf8") as f:
        for l in f:
            l = l.rstrip("\r\n")
            if l.startswith("#"):
                head.append(l)
            elif l:
                kind, rest = l.split(" ", 1)
                kinds[kind].append(rest)
    return head, kinds


def keys_in(folder, name):
    p = os.path.join(folder, name)
    return KEY.findall(open(p, encoding="utf8").read()) if os.path.exists(p) else []


def families(t, early, listed):
    """What the title is held for, by family: pipelines, programs new to the hold and their driver seconds."""
    rows, done = C.defaultdict(lambda: [0, 0, 0, 0.0]), set()
    def add(row, key):
        new = [h for h in t.programs[key] if h not in done]
        done.update(new)
        cost = sum(t.seconds(h) for h in new if t.stage[h] != "vertex")
        rows[row] = [x + y for x, y in zip(rows[row], (1, len(new), sum(t.seconds(h) >= HEAVY_S for h in new), cost))]
    rest = [k for k in t.programs if early(k)]
    for k in filter(early, listed):
        add("listed", k)
    resolves = lambda k: any("CS_RaytracingResolve" in t.name[h] for h in t.programs[k])
    listed = set(listed)
    for k in rest:
        if k not in listed and t.held_by_rule(k) and not resolves(k):
            add(t.group(k), k)
    for k in rest:
        if k not in listed and (resolves(k) or not t.held_by_rule(k)):
            add("resolves" if resolves(k) else "not held", k)
    print("family | pipelines | new programs | of 0.5 s or more | driver s")
    for row, (n, programs, heavy, cost) in rows.items():
        print(f"{row} | {n} | {programs} | {heavy} | {cost:.0f}")


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    here = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "crates", "larp-game", "src", "hot_pipelines")
    a.add_argument("--table", required=True)
    a.add_argument("--logs", nargs="+", required=True)
    a.add_argument("--own", nargs="*", default=[])
    a.add_argument("--list", default=(glob.glob(os.path.join(here, "*.txt")) or [None])[0])
    a.add_argument("--first", type=int, default=83_498)
    a.add_argument("--base-s", type=float, default=300)
    a.add_argument("--next-s", type=float, default=1000)
    a.add_argument("--check", nargs="*", default=[])
    a.add_argument("--write", action="store_true")
    a = a.parse_args()

    t = Table(a.table)
    head, kinds = read_list(a.list)
    listed = set(kinds["g"]) | set(kinds["c"]) | set(kinds["q"])
    early = lambda k: k in t.programs and t.order[k] < a.first
    forms = t.late_forms(a.first)
    held = {h for k in listed if early(k) for h in t.programs[k]}
    late = {h for k in listed if k in t.programs and not early(k) for h in t.programs[k]} - held
    print(f"late forms: {len(forms)}; programs of listed pipelines the title creates only in play: {len(late)}")
    sessions = all_waits(a.logs)
    order, who = rank(t, sessions, held)
    ahead = {h for k in t.programs if early(k) for h in t.programs[k]}
    order = [h for h in order if h in ahead]
    if a.check:
        covers(t, order, held, all_waits(a.check))

    # The variants: newer logs name them; in those of 1.0.11 a wait with every program held was for the fading form.
    pairs, fades = C.defaultdict(set), C.defaultdict(set)
    for player, _, waits, fading in sessions:
        for key in fading:
            if key in t.base:
                fades[t.base[key]].add(player)
        for _, programs, compute in waits:
            if not compute and programs:
                pairs[frozenset(programs)].add(player)
    quads = set(kinds["q"])
    before = len(quads)
    for d in a.own:
        quads.update(k for k in keys_in(d, "quad-pipelines.txt") if k in t.programs)
    for pair, players in pairs.items():
        states = t.pairs.get(pair, [])
        if states and len(players) >= 2 and all(k in listed for k in states):
            quads.update(states)
    quads.update(k for k, players in fades.items() if len(players) >= 2)
    print(f"variants: {before} listed, {len(quads)} now")

    ours = [k for d in a.own for k in keys_in(d, "drawn-pipelines.txt") if k in t.programs and k not in listed]
    ours = {h for k in ours for h in t.programs[k]} - held
    files = {t.file(h) for h in held if t.stage[h] in ("mesh", "pixel")} - {None}
    # (what is held for is waited for no more: a program once in the base set stays)
    before = {h for k in kinds["b"] if k in t.programs for h in t.programs[k]}
    sure = lambda h: bool(who.get(h)) or h in ours or h in before or h in late or (
        t.file(h) in files and PASSES.search(t.name[h]) and not SELDOM.search(t.name[h]))
    first = [h for h in order if sure(h)]
    spent = sum(map(t.seconds, first))
    print(f"base: {len(first)} programs waited for, of our own or passes of files held, {spent:.0f} s of driver time")
    chosen = set(first)
    for h in order:
        if h not in chosen and spent + t.seconds(h) <= a.base_s:
            chosen.add(h)
            spent += t.seconds(h)
    base = [h for h in order if h in chosen]
    after, more = [], 0
    for h in order:
        if h not in chosen and more + t.seconds(h) <= a.next_s:
            after.append(h)
            more += t.seconds(h)
    # Compute: the ones waited for in the base, the others last of what is next (settings choose among them), without
    # the resolves of materials seen in reflections, a second or more each and never waited for by more than one.
    asked = C.Counter({h: 1 for h in before})
    asked.update(h for _, _, waits, _ in sessions for _, programs, compute in waits if compute for h in programs)
    compute = [h for h in t.stage if t.stage[h] == "compute" and h not in held and h in ahead]
    base += [h for h in compute if asked[h]]
    seldom = [h for h in compute if not asked[h] and "CS_RaytracingResolve" not in t.name[h]]
    after += sorted(seldom, key=t.seconds)
    waited = set(pairs)
    b = [k for k in one_for_each(t, base, held, waited, early) if k not in listed and k not in quads]
    n = one_for_each(t, after, held | chosen, waited, early)
    # Other states of the pairs waited for: a millisecond each once their programs are there.
    states = sorted((k for p in pairs for k in t.pairs.get(p, []) if early(k)), key=lambda k: (-len(pairs[frozenset(t.programs[k])]), t.order[k]))
    taken = listed | set(b) | quads
    n = [k for k in dict.fromkeys(states + n) if k not in taken and not t.held_by_rule(k)]
    families(t, early, [k for k in t.programs if k in listed or k in quads or k in set(b)])
    print(f"written: b {len(b)} for {len(base)} programs, {spent:.0f} s; n {len(n)}, {more:.0f} s and "
          f"{sum(map(t.seconds, seldom)):.0f} s of compute more")
    left = sum(t.seconds(h) for h in order) - spent - more
    print(f"of neither: {sum(h not in chosen for h in order) - len(after) + len(seldom)} programs, {left:.0f} s")
    if a.write:
        out = head + [f"{k} {x}" for k in "cg" for x in kinds[k]] + [f"q {k}" for k in sorted(quads)]
        out += sorted(f"l {k} " + ",".join(f"{i}={v}" for i, v in d) for _, k, d in forms)
        out += [f"b {k}" for k in b] + [f"n {k}" for k in n] + [f"t {x}" for x in kinds["t"]]
        with open(a.list, "w", encoding="utf8", newline="\r\n") as f:
            f.write("\n".join(out) + "\n")


if __name__ == "__main__":
    main()
