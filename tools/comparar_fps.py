"""Lê logs locais do Larp e compara janelas de FPS base; com um CSV de quadros
(LARP_DIAG_CSV / LARP_FLIGHT) resume percentis e lows. Requer Python 3.9+.

Definições (as mesmas de larp_core::diag): percentil nearest-rank
(rank = ceil(p/100 * n)); low de 1% / 0,1% = inverso da média dos
ceil(n*0,01) / ceil(n*0,001) quadros mais lentos. 1000/p99 é outro
número (percentile low) e nunca é misturado com o worst-k. Quadros do
título, imagens geradas e flips são relógios distintos, nunca somados.
"""
import argparse
import csv
import math
import os
import re
from datetime import datetime
from pathlib import Path
from statistics import median

ANSI = re.compile(r"\x1b\[[0-9;]*m")
FRAME = re.compile(r"([\d.]+) fps, ([\d.]+) ms/frame .*?, (\d+) draws/frame")
DROPS = re.compile(r"dropped per frame: (\d+) without a host pipeline \(\d+ being made\), (\d+) indirect executions")
# The count is intervals between title presents (frames - 1), nearest-rank
# percentiles of that window only; older logs said "presents over N frames".
INTERVALS = re.compile(r"times between (?:title )?presents over (\d+) (?:intervals|frames).*?95th percentile ([\d.]+), 99th ([\d.]+),")
FPS_WINDOW = re.compile(r"fps window (\d+) frames in (\d+\.\d+) ms")
CPU_WINDOW = re.compile(r"thread cpu window: frames=(\d+) ms/frame (\S+)")
CPU_LABELS = (("process", "Processo"), ("update", "Atualização"), ("render", "Render"),
              ("submit", "Envio"), ("record", "Gravação"), ("audio", "Áudio"), ("background", "Segundo plano"))
VARIATION = re.compile(r"longest ([\d.]+); change from one to the next: median [\d.]+ ms, 95th percentile ([\d.]+)")
MEM = re.compile(r"card memory: the card's own (\d+) MB in use of a budget of (\d+) MB")
RESOLUTION = re.compile(r"DLSS: feature made render=(\d+x\d+) output=(\d+x\d+)")
DRAW_WINDOW = re.compile(r"mesh draw window (\d+): grouped=(true|false) settling=(true|false) calls_saved=(\d+)")
ANTILAG_WINDOW = re.compile(r"anti-lag window (\d+): off=(true|false) valid=(true|false) "
                            r"ticks=(\d+) tick_ms=(\d+\.\d+)")
CLAMP_WINDOW = re.compile(r"mesh clamp window (\d+): reuse=(true|false) settling=(true|false) records=(\d+)")
PIPELINE_WINDOW = re.compile(r"mesh pipeline window (\d+): defer=(true|false) settling=(true|false) "
                             r"immediate=(\d+) deferred=(\d+) missing=(\d+)")
CULL_WINDOW = re.compile(r"small cull window (\d+): raised=(true|false) valid=(true|false) "
                         r"checks=(\d+) base=([\d.]+) high=([\d.]+)")
POOL_WINDOW = re.compile(r"mesh pool window (\d+): reuse=(true|false) settling=(true|false) pairs_reused=(\d+)")
BINDS_WINDOW = re.compile(r"mesh binds window (\d+): skip=(true|false) settling=(true|false) "
                          r"args_saved=(\d+) pipelines_saved=(\d+)")
THREAD_WINDOW = re.compile(r"frame threads window: (on|off) \((frame(?:\+bg(?:\+audio)?)?)\)")
AUDIO = re.compile(r"dsp commands (\d+) in [\d.]+ ms \(longest [\d.]+ ms, (\d+) over 5 ms\); "
                   r"xma passes (\d+), slow\(>=4 ms\) \d+, late\(>10 ms gap\) (\d+), dry blocks (\d+)")
SUBMIT_WINDOW = re.compile(
    r"texture submit window (\d+): fast=(true|false) settling=(true|false) submits=(\d+) ops=(\d+) "
    r"ms/frame mips=([\d.]+) queue=([\d.]+) drain=([\d.]+) slots=([\d.]+) buffers=([\d.]+)")
SUBMIT_STEPS = ("Mips", "Fila", "Cópias", "Slots", "Buffers")
GAP_FIELDS = ("pre_close", "ready", "queue", "sweep_lock", "prepare", "textures", "tail", "unknown")
GAP_LABELS = ("Antes de fechar a última lista", "Lista pronta até chamada do jogo",
              "Chamada até início do envio", "Varredura e bloqueio do envio",
              "Preparação das listas", "Texturas e buffers", "Finalização até envio à GPU",
              "Sem atribuição")
DELIVERY = re.compile(r"graphics pending ms/frame: " + " ".join(k + r"=(\d+\.\d+)" for k in GAP_FIELDS))
SOURCE_FIELDS = ("main", "present", "ahead_graphics", "ahead_compute",
                 "clock", "missing", "order", "before_present", "unlinked")
SOURCES = re.compile(r"graphics pending sources ms/frame: " +
                     " ".join(k + r"=(\d+\.\d+)" for k in SOURCE_FIELDS))
PENDING_STRETCHES = re.compile(r"between lists: a submission not yet sent [\d.]+ \(([\d.]+), ([\d.]+)\)")
ORIGINS = ("principal", "apresentação", "auxiliar de gráficos", "auxiliar de compute")
REASONS = ("calibração incerta", "início ausente", "marcas fora de ordem",
           "antes da apresentação", "sem vínculo com chamada do jogo")
DRAW_SAMPLE = re.compile(r"mesh draw grouping sample: ([\d.]+) calls/frame, ([\d.]+) candidates/frame, "
                         r"scan ([\d.]+) ms/frame, ExecuteIndirect ([\d.]+) ms/frame")
STAMP = re.compile(r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?)Z")
BANDS = [(1500, 3500), (3500, 5500), (5500, 7000), (7000, math.inf)]
# Linha de diagnósticos de 5 s (PR-1). Logs atuais não emitem mais
# "fps window ...": sem esta linha, `frames` nunca era preenchido (D1-25).
DIAG5S = re.compile(
    r"diag5s frames=(\d+) title_ms n=(\d+) p50=([\d.]+) p95=([\d.]+) p99=([\d.]+) "
    r"p99\.9=([\d.]+) max=([\d.]+) over50=(\d+) low1_fps=([\d.]+)\(k=(\d+)\) "
    r"low0\.1_fps=([\d.]+)\(k=(\d+)\)")


def _read_windows(path):
    with path.open("rb") as stream:
        enc = "utf-16" if stream.read(2) in (b"\xff\xfe", b"\xfe\xff") else "utf-8-sig"
    origin = last_mem = intervals = current = resolution = None
    samples = []
    with path.open(encoding=enc, errors="replace") as stream:
        for raw in stream:
            line = ANSI.sub("", raw)
            stamp = STAMP.match(line)
            if not stamp:
                continue
            t = datetime.fromisoformat(stamp[1])
            if origin is None:
                origin = t
            seconds = (t - origin).total_seconds()
            if m := RESOLUTION.search(line):
                resolution = m.groups()
            # Step reports are per second, before the roughly five-second FPS report.
            if m := DRAW_SAMPLE.search(line):
                samples.append(tuple(map(float, m.groups())))
            if m := MEM.search(line):
                last_mem = seconds, int(m[2]) - int(m[1])
            # Meter::intervals_line is printed immediately before the FPS line.
            if m := INTERVALS.search(line):
                intervals = seconds, float(m[2]), float(m[3]), VARIATION.search(line), int(m[1])
            if m := FRAME.search(line):
                previous = current
                if current is not None:
                    yield current
                current = dict(s=seconds, fps=float(m[1]), ms=float(m[2]), draws=int(m[3]))
                if full := FPS_WINDOW.search(line):
                    frames, duration = int(full[1]), float(full[2])
                    if frames > 0 and duration > 0:
                        current.update(frames=frames, fps=frames * 1000 / duration, ms=duration / frames)
                if dropped := DROPS.search(line):
                    current["drops"] = tuple(map(int, dropped.groups()))
                if samples:
                    current["samples"] = samples
                    samples = []
                if resolution:
                    current["resolution"] = resolution
                if intervals and 0 <= seconds - intervals[0] < 1:
                    # Historical FPS lines were one-second samples. Only estimate elapsed
                    # time between adjacent reports, before filtering. Draws cannot be recovered.
                    if previous and not full and intervals[4] and 4.9 <= seconds - previous["s"] <= 7:
                        # The intervals counted end at this report's present and begin
                        # at the last report's, so intervals / elapsed is the rate.
                        current["estimated_fps"] = intervals[4] / (seconds - previous["s"])
                    current.update(p95=intervals[1], p99=intervals[2])
                    if tail := intervals[3]:
                        current.update(longest=float(tail[1]), variation=float(tail[2]))
                intervals = None
                if last_mem and 0 <= seconds - last_mem[0] <= 12:
                    current["room"] = last_mem[1]
            elif current is not None and (m := CPU_WINDOW.search(line)):
                if int(m[1]) == current.get("frames"):
                    cpu = {}
                    for item in m[2].split(","):
                        if sample := re.fullmatch(r"([a-z]+):(\d+\.\d+)", item):
                            cpu.setdefault(sample[1], []).append(float(sample[2]))
                    if cpu:
                        current["cpu"] = cpu
            elif current is not None and (m := THREAD_WINDOW.search(line)):
                current.update(priority=m[1] == "on", policy=m[2])
                if health := AUDIO.search(line):
                    current["audio"] = tuple(map(int, health.groups()))
            elif current is not None and (m := DRAW_WINDOW.search(line) or POOL_WINDOW.search(line)):
                variant = "Reusar" if m.re is POOL_WINDOW else "Agrupar"
                if "window" in current:
                    variant = "Misto"
                current.update(window=int(m[1]), variant=variant, active=m[2] == "true",
                               settling=m[3] == "true", saved=int(m[4]))
            elif current is not None and (m := SUBMIT_WINDOW.search(line) or BINDS_WINDOW.search(line)):
                # Host emits the mesh marker first. Only a fixed pool may accompany this test.
                pool = (current.get("variant") == "Reusar" and current["active"]
                        and not current["settling"] and current["window"] == int(m[1]))
                variant = "Envio" if m.re is SUBMIT_WINDOW else "Estado"
                if not pool and "window" in current:
                    variant = "Misto"
                current.update(window=int(m[1]), variant=variant, active=m[2] == "true",
                               settling=m[3] == "true", pool=pool)
                if m.re is BINDS_WINDOW:
                    current.update(args_saved=int(m[4]), pipelines_saved=int(m[5]), saved=int(m[4]) + int(m[5]))
                else:
                    steps = tuple(map(float, m.groups()[5:]))
                    current.update(submits=int(m[4]), ops=int(m[5]), steps=steps, texture_ms=sum(steps))
            elif current is not None and (m := CULL_WINDOW.search(line)):
                n, raised = int(m[1]), m[2] == "true"
                levels = float(m[5]), float(m[6])
                fixed = (current.get("variant") == "Estado" and current.get("pool")
                         and current["active"] and not current["settling"] and raised == (n % 6 >= 3))
                valid = m[3] == "true" and int(m[4]) > 0 and 0 <= levels[0] < levels[1] <= 4
                current.update(window=n, variant="Objetos" if fixed else "Misto", active=raised,
                               settling=n % 3 == 0 or not valid, levels=levels)
            elif current is not None and (m := PIPELINE_WINDOW.search(line)):
                n, active = int(m[1]), m[2] == "true"
                immediate, deferred, missing = map(int, m.groups()[3:])
                fixed = (current.get("variant") == "Estado" and current.get("pool")
                         and current["active"] and not current["settling"] and current["window"] == n)
                confirmed = (deferred > 0 and not immediate) if active else (immediate > 0 and not deferred)
                current.update(window=n, variant="Pipeline" if fixed else "Misto", active=active,
                               settling=m[3] == "true" or not confirmed, records=deferred, missing=missing)
            elif current is not None and (m := CLAMP_WINDOW.search(line)):
                n, active, settling, records = int(m[1]), m[2] == "true", m[3] == "true", int(m[4])
                fixed = (current.get("variant") == "Estado" and current.get("pool")
                         and current["active"] and not current["settling"] and current["window"] == n)
                current.update(window=n, variant="Clamp" if fixed else "Misto", active=active,
                               settling=settling, records=records)
            elif current is not None and (m := ANTILAG_WINDOW.search(line)):
                n, off = int(m[1]), m[2] == "true"
                fixed = (current.get("variant") == "Estado" and current.get("pool")
                         and current["active"] and not current["settling"] and current["window"] == n
                         and off == (n % 6 >= 3))
                valid = m[3] == "true" and int(m[4]) > 0
                current.update(window=n, variant="SemAntiLag" if fixed else "Misto", active=off,
                               settling=n % 3 == 0 or not valid, ticks=int(m[4]), tick_ms=float(m[5]))
            elif current is not None and (m := DELIVERY.search(line)):
                current["delivery"] = tuple(map(float, m.groups()))
            elif current is not None and (m := SOURCES.search(line)):
                current["sources"] = tuple(map(float, m.groups()))
            elif current is not None and "the card's time by what ran" in line:
                lost = re.search(r"([\d.]+) marks not taken", line)
                if not lost or float(lost[1]) != 0:
                    current["incomplete"] = True
                    continue
                for field, key in (("gfx", "graphics queue"), ("compute", "compute queue"),
                                   ("sent", "between lists: a submission sent and not begun"),
                                   ("late", "between lists: a submission not yet sent")):
                    if v := re.search(re.escape(key) + r" ([\d.]+)", line):
                        current[field] = float(v[1])
                if m := PENDING_STRETCHES.search(line):
                    current["pending_count"], current["pending_peak"] = map(float, m.groups())
                # Only the heaviest zones are logged. Never fill a missing pass with zero.
                passes = [re.search(r"; layer: mesh records batch, " + step + r" ([\d.]+) ", line)
                          for step in ("clamps", "compute", "draws")]
                if all(passes):
                    current["mesh_steps"] = tuple(float(v[1]) for v in passes)
                    current["mesh"] = sum(current["mesh_steps"])
            elif current is not None and (m := DIAG5S.search(line)):
                current.update(
                    frames=int(m[1]), title_n=int(m[2]), title_p50=float(m[3]),
                    p95=float(m[4]), p99=float(m[5]), title_p999=float(m[6]),
                    longest=float(m[7]), over50=int(m[8]),
                    low1=float(m[9]), low1_k=int(m[10]),
                    low01=float(m[11]), low01_k=int(m[12]))
            elif current is not None and "frame timeline (" in line:
                if v := re.search(r"recording phase ([\d.]+)/", line):
                    current["record"] = float(v[1])
    if current is not None:
        yield current


def read_log(path):
    """Label actual scheduling blocks before filtering menus or incomplete GPU readings."""
    previous = None
    block = position = 0
    partial = False
    for seq, row in enumerate(_read_windows(path)):
        if "priority" not in row:
            previous = None
            yield row
            continue
        # Thread policy uses a wall clock. The first block can be longer and a
        # long frame can shorten later blocks. Never infer this switch from n % 6.
        window = row.get("window", seq)
        active = row["priority"]
        if (previous is None or window != previous["window"] + 1
                or not 0 < row["s"] - previous["s"] <= 8):
            block += 2
            position = 0
            partial = seq != 0
        elif active != previous["active"]:
            block += 1
            position = 0
            partial = False
        else:
            position += 1
        fixed = row.get("variant")
        compatible = (fixed is None or
                      (fixed in ("Reusar", "Estado") and row["active"] and not row["settling"]))
        row.update(window=window, variant="Prioridade" if compatible else "Misto",
                   active=active, settling=partial or position == 0, block=block, position=position,
                   fixed=fixed, pool=row.get("pool", fixed == "Reusar"))
        previous = row
        yield row


def sustained(rows, minimum, complete=False):
    """Require two consecutive valid readings when filtering for sustained load."""
    previous_ok = False
    for r in rows:
        valid = r["draws"] >= minimum and (not complete or "gfx" in r)
        if valid and (not minimum or previous_ok):
            yield r
        previous_ok = valid


def select_windows(windows, minimum, complete, start, end):
    # Keep the preceding window as context even when it falls outside the time range.
    windows = list(windows)
    rows = [r for r in sustained(windows, minimum, complete) if start <= r["s"] < end]
    if minimum or complete:
        interval = [r for r in windows if start <= r["s"] < end]
        low = sum(r["draws"] < minimum for r in interval)
        missing = sum(r["draws"] >= minimum and "gfx" not in r for r in interval) if complete else 0
        first = len(interval) - low - missing - len(rows)
        print(f"Filtros mantiveram {len(rows)}/{len(interval)} janelas. "
              f"Abaixo de {minimum} desenhos por quadro — {low}. "
              f"Excluídas por marcas incompletas — {missing}. Sem janela anterior válida — {first}.")
    return rows


def describe(label, rows):
    if not rows:
        return
    def stat(key, func=median):
        xs = [r[key] for r in rows if key in r]
        return "-" if not xs else f"{func(xs):.2f}".replace(".", ",")
    p90 = lambda xs: sorted(xs)[math.ceil(.90 * len(xs)) - 1]
    cols = (len(rows), stat("draws"), stat("fps"), stat("ms"), stat("ms", p90), stat("p95"), stat("p99"),
            stat("gfx"), stat("mesh"), stat("compute"), stat("late"), stat("sent"), stat("record"), stat("room", min))
    print(f"{label:<13}" + "".join(f"{str(v):>9}" for v in cols))


def describe_timing(rows):
    legacy = [r for r in rows if "frames" not in r]
    if legacy:
        print(f"Log antigo em {len(legacy)} janelas. A tabela mantém FPS, tempo de quadro e desenhos "
              "do último segundo. Os percentis cobrem a janela inteira.")
        estimates = [r["estimated_fps"] for r in legacy if "estimated_fps" in r]
        if estimates:
            print(f"Estimativa pelos horários e apresentações em {len(estimates)} janelas completas — "
                  f"mediana de {median(estimates):.2f} FPS, 20 FPS ou mais em "
                  f"{sum(f >= 20 for f in estimates)}/{len(estimates)}. "
                  "Os desenhos da janela inteira são desconhecidos. Estimativa fora dos pares.")
        if any(r.get("variant") == "Envio" for r in legacy):
            print("Tempos de textura antigos divididos pelos quadros do último segundo. "
                  "Valores por quadro das etapas de envio omitidos.")
    else:
        print(f"FPS e desenhos da janela inteira em {len(rows)} janelas, "
              f"{sum(r['frames'] for r in rows)} quadros.")


def describe_cpu(rows, matched=()):
    stable = [r for r in rows if not r.get("settling") and "cpu" in r]
    if not stable:
        return
    print(f"CPU em {len(stable)} janelas estáveis. Medianas em ms de execução por quadro, sem esperas bloqueadas. "
          "Processo inclui todas as threads. As funções podem rodar em paralelo.")
    if matched:
        print(f"Dif. soma é a mediana de {matched[0][1]['variant']} menos Base nos pares medidos.")
    print(f"{'Função':<16}{'Janelas':>8}{'Soma':>10}{'Maior thread':>15}" +
          (f"{'Pares':>8}{'Dif. soma':>12}" if matched else ""))
    for role, label in CPU_LABELS:
        samples = [r["cpu"][role] for r in stable if role in r["cpu"]]
        if not samples:
            continue
        peak = "-" if role == "process" else f"{median(map(max, samples)):.2f}"
        line = f"{label:<16}{len(samples):>8}{median(map(sum, samples)):>10.2f}{peak:>15}"
        if matched:
            deltas = [sum(b["cpu"][role]) - sum(a["cpu"][role]) for a, b in matched
                      if role in a.get("cpu", {}) and role in b.get("cpu", {})]
            diff = f"{median(deltas):+.2f}" if deltas else "-"
            line += f"{len(deltas):>8}{diff:>12}"
        print(line)


def load_pairs(rows, rejected=None):
    """Two stable positions on each side per cycle. Compare both assignments
    without using the FPS outcome to select one or counting a window twice."""
    windows = {r["window"]: r for r in rows if not r["settling"]}
    for cycle in sorted({n // 6 for n in windows}):
        def match(positions):
            result = []
            for i, j in zip((1, 2), positions):
                a, b = windows.get(6 * cycle + i), windows.get(6 * cycle + j)
                if not a or not b or a["active"] or not b["active"] or not b["records"] or a["records"]:
                    continue
                if "resolution" not in a or a["resolution"] != b.get("resolution"):
                    continue
                if not 10 <= b["s"] - a["s"] <= 21 or not a["draws"]:
                    continue
                change = abs(b["draws"] - a["draws"]) / a["draws"]
                if change > .05:
                    if rejected is not None:
                        rejected.append((change, a["draws"], b["draws"]))
                    continue
                if a["variant"] == "Pipeline" or any(
                        lo <= a["draws"] < hi and lo <= b["draws"] < hi for lo, hi in BANDS):
                    result.append((a, b))
            return result
        def score(matches):
            return len(matches), -sum(abs(b["draws"] - a["draws"]) / a["draws"] for a, b in matches)
        yield from max(match((4, 5)), match((5, 4)), key=score)


def pairs(rows, rejected=None):
    """Match equal positions of adjacent baseline and experiment blocks."""
    stable = [r for r in rows if "window" in r and not r["settling"]]
    if stable and stable[0]["variant"] in ("Clamp", "Pipeline") and all(
            r["variant"] == stable[0]["variant"] for r in stable):
        yield from load_pairs(stable, rejected)
        return
    def slot(r):
        return (r["block"], r["position"]) if "block" in r else divmod(r["window"], 3)
    by_id = {slot(r): r for r in stable}
    for (block, pos), base in by_id.items():
        group = by_id.get((block + 1, pos))
        if not group or not pos or base["active"] or not group["active"]:
            continue
        if "block" not in base and block % 2:
            continue
        if base["variant"] != group["variant"] or base["variant"] == "Misto":
            continue
        if any(base.get(k) != group.get(k) for k in ("resolution", "policy", "fixed", "pool")):
            continue
        if base["variant"] == "Objetos":
            # A lower draw count is the expected effect. Matching on it would
            # preferentially discard the most effective comparisons.
            if (base["draws"] >= 3500 and "resolution" in base and base["levels"] == group["levels"]
                    and 10 <= group["s"] - base["s"] <= 21):
                yield base, group
            continue
        if base["variant"] == "SemAntiLag" and (
                not 10 <= group["s"] - base["s"] <= 21 or "resolution" not in base
                or abs(group["draws"] - base["draws"]) > base["draws"] * .05):
            continue
        if any(low <= base["draws"] < high and low <= group["draws"] < high for low, high in BANDS):
            yield base, group


def describe_audio(matched):
    readings = [(a["audio"], b["audio"]) for a, b in matched if "audio" in a and "audio" in b]
    if not readings:
        print("Sem contadores de áudio nos pares.")
        return
    def rate(n, total):
        return f"{n / total:.2%}" if total else "sem amostras"
    print(f"Áudio em {pair_count(readings)}. Contadores do decodificador e do processamento de áudio.")
    for side, label in enumerate(("Base", "Prioridade")):
        calls, slow, passes, late, dry = map(sum, zip(*(pair[side] for pair in readings)))
        print(f"{label} — DSP acima de 5 ms em {rate(slow, calls)}, "
              f"intervalos XMA acima de 10 ms em {rate(late, passes)}, blocos sem dados {dry}.")
    comparable = [(a, b) for a, b in readings if a[2] and b[2]]
    if comparable:
        worse = sum(b[3] * a[2] > a[3] * b[2] for a, b in comparable)
        print(f"A taxa de intervalos longos de áudio aumentou em {worse}/{len(comparable)} com prioridade.")


def describe_sources(group):
    if not any("sources" in r for r in group):
        return
    verified = []
    for row in group:
        src = row.get("sources")
        if (src and abs(sum(src[:4]) - row["late"]) <= 0.002
                and abs(sum(src[4:]) - row["delivery"][-1]) <= 0.002):
            verified.append(src)
    # Avoid comparing a subset's origins with the group's time by stage.
    if len(verified) != len(group):
        print(f"  Origem omitida. Somas compatíveis em {len(verified)}/{len(group)} janelas.")
        return
    means = [sum(xs) / len(group) for xs in zip(*verified)]
    print("  Pendente por origem do envio — " + ", ".join(
        f"{name} {ms:.3f} ms" for name, ms in zip(ORIGINS, means[:4])) + ".")
    reasons = [f"{name} {ms:.3f} ms" for name, ms in zip(REASONS, means[4:]) if ms > 0]
    if reasons:
        print("  Motivos da parcela sem atribuição — " + ", ".join(reasons) + ".")


def checked_delivery(r):
    return ("delivery" in r and "gfx" in r and not r.get("incomplete") and "late" in r
            and abs(sum(r["delivery"]) - r["late"]) <= 0.002)


def describe_delivery(rows):
    marked = [r for r in rows if "delivery" in r]
    if not marked:
        return
    # Independent rounding of eight stages and the original aggregate, both in ms.
    checked = [r for r in marked if checked_delivery(r)]
    print(f"Envio pendente na fila gráfica. Soma conferida em {len(checked)}/{len(marked)} janelas.")
    missing = sum("late" not in r for r in marked)
    if missing:
        print(f"Total independente ausente em {missing} janelas. Essas janelas ficaram fora da decomposição.")
    if not checked:
        print("Sem janelas com marcas completas e total de envio compatível.")
        return
    print("Estimativa de onde o intervalo ocorreu. Os tempos incluem esperas e já fazem parte de Pendente.")
    if not any("sources" in r for r in checked):
        print("Este log não registrou a origem dos envios nem os motivos da parcela sem atribuição.")
    for label, select in (("Quadro acima de 50 ms com fila gráfica até 50 ms",
                           lambda r: r["ms"] > 50 >= r["gfx"]),
                          ("Fila gráfica acima de 50 ms", lambda r: r["gfx"] > 50),
                          ("Quadro e fila gráfica até 50 ms", lambda r: max(r["ms"], r["gfx"]) <= 50)):
        group = [r for r in checked if select(r)]
        if not group:
            continue
        # Use means over the same windows so the components add to the displayed total.
        means = [sum(xs) / len(group) for xs in zip(*(r["delivery"] for r in group))]
        total = sum(means)
        count = "1 janela" if len(group) == 1 else f"{len(group)} janelas"
        print(f"{label} — {count}, média de {total:.2f} ms pendentes por quadro.")
        if all("pending_count" in r for r in group):
            print(f"  Mediana de {median(r['pending_count'] for r in group):.2f} intervalos pendentes por quadro. "
                  f"Maior intervalo observado no grupo — {max(r['pending_peak'] for r in group):.2f} ms.")
        if total > 0:
            for stage, ms in sorted(zip(GAP_LABELS, means), key=lambda pair: -pair[1]):
                print(f"  {stage:<35} {ms:6.2f} ms  {ms / total:5.1%}")
        describe_sources(group)


def pair_count(items):
    return "1 par" if len(items) == 1 else f"{len(items)} pares"


def describe_tail(matched):
    valid = [(a, b) for a, b in matched if "p99" in a and "p99" in b]
    if not valid:
        return
    print("Medianas das diferenças por carga. Valores negativos indicam redução do tempo.")
    for low, high in BANDS:
        band = [(a, b) for a, b in valid if low <= a["draws"] < high]
        if not band:
            continue
        n = len(band)
        label = f"{low}+" if math.isinf(high) else f"{low}-{high-1}"
        frame = median(b["ms"] - a["ms"] for a, b in band)
        tail = [b["p99"] - a["p99"] for a, b in band]
        print(f"{label} desenhos — quadro {frame:+.2f} ms, P99 {median(tail):+.2f} ms. "
              f"P99 maior em {sum(d > 0 for d in tail)}/{n}.")


def describe_pipeline(matched):
    print("Descartes por quadro. Mediana das diferenças de Pipeline menos Base.")
    valid = [(a, b) for a, b in matched if "drops" in a and "drops" in b]
    if len(valid) != len(matched):
        print(f"Contadores de descartes disponíveis em {len(valid)}/{len(matched)} pares.")
    if valid:
        for i, label in enumerate(("Sem pipeline", "Execuções indiretas")):
            delta = [b["drops"][i] - a["drops"][i] for a, b in valid]
            print(f"{label} {median(delta):+.1f}, mais descartes em {sum(d > 0 for d in delta)}/{len(delta)}.")
    clean = [(a, b) for a, b in valid if not (a["missing"] or b["missing"])
             and all(y <= x for x, y in zip(a["drops"], b["drops"]))]
    if clean:
        delta = median(b["ms"] - a["ms"] for a, b in clean)
        print(f"Sem aumento de descartes nem falha de clamp, {pair_count(clean)} e mediana de {delta:+.2f} ms/quadro.")
    else:
        print("Nenhum par confirmado sem aumento de descartes e sem falha de clamp.")


def describe_groups(rows):
    samples = [sample for r in rows for sample in r.get("samples", [])]
    if samples:
        calls, candidates, scan, execute = map(median, zip(*samples))
        print(f"Diagnóstico sem agrupar, medianas de {len(samples)} medições por segundo. "
              f"{calls:.1f} chamadas gráficas por quadro, {candidates:.1f} potencialmente evitáveis. "
              f"Comparação {scan:.3f} ms, ExecuteIndirect {execute:.3f} ms de CPU somados entre threads.")
    marked = [r for r in rows if "window" in r]
    if not marked:
        describe_cpu(rows)
        return
    variant = marked[0]["variant"]
    profiles = {(r["variant"], r.get("pool"), r.get("policy"), r.get("fixed")) for r in marked}
    if variant == "Misto" or len(profiles) != 1:
        print("Experimentos misturados. Rode cada comparação separadamente.")
        return
    stable = [r for r in marked if not r["settling"]]
    base = [r for r in stable if not r["active"]]
    enabled = [r for r in stable if r["active"]]
    if variant == "Objetos":
        total = len(enabled)
        print(f"Visibilidade de objetos pequenos. Descartadas {len(marked) - len(stable)} janelas "
              "de transição ou sem confirmação do valor aplicado.")
        if not stable:
            print("Nenhum valor confirmado. Confira as opções small_cull_threshold e draw_scale.")
            return
        original, high = stable[0]["levels"]
        print(f"Limite de tamanho na Base {original:g}, em Objetos {high:g}. "
              "O teste pode ocultar objetos pequenos à distância.")
    elif variant == "Pipeline":
        total = sum(r["records"] for r in enabled)
        print(f"Pipeline adiado até a execução do lote. Descartadas {len(marked) - len(stable)} janelas "
              f"de transição ou sem confirmação. {total} registros, {2 * total} configurações antecipadas evitadas.")
        print(f"Registros sem argumentos de clamp nas janelas estáveis. Base {sum(r['missing'] for r in base)}, "
              f"Pipeline {sum(r['missing'] for r in enabled)}.")
    elif variant == "Clamp":
        total = sum(r["records"] for r in enabled)
        print(f"Reuso de estado dos clamps. Descartadas {len(marked) - len(stable)} janelas de transição. "
              f"{total} registros com reuso, {4 * total} chamadas de estado evitadas.")
        print("Estado de geometria fixo. Pares do mesmo ciclo com até 5% de diferença nos desenhos, "
              "sem repetir janelas e com separação de 10 a 21 segundos.")
    elif variant == "SemAntiLag":
        total = sum(r["ticks"] for r in enabled)
        print("Anti-Lag 2 ligado na Base e desligado em SemAntiLag. Estado fixo nos dois modos.")
        print(f"Descartadas {len(marked) - len(stable)} janelas de transição ou sem confirmação. "
              "Os pares exigem até 5% de diferença nos desenhos e separação de 10 a 21 segundos.")
    elif variant == "Prioridade":
        total = len(enabled)
        print(f"Prioridade das threads ({marked[0]['policy']}). "
              f"Descartadas {len(marked) - len(stable)} janelas de transição.")
        if marked[0]["fixed"] == "Estado":
            print("Omissão de chamadas de estado repetidas ligada nos dois modos.")
    else:
        title, unit, counter = {
            "Reusar": ("Reuso de argumentos na CPU", "pares de vetores reaproveitados", "saved"),
            "Agrupar": ("Agrupamento de desenhos", "chamadas evitadas", "saved"),
            "Envio": ("Preparação de texturas na CPU", "envios medidos", "submits"),
            "Estado": ("Estado de geometria", "chamadas de estado evitadas", "saved"),
        }[variant]
        total = sum(r[counter] for r in enabled)
        print(f"{title}. Descartadas {len(marked) - len(stable)} janelas de transição. "
              f"{total} {unit} nas janelas estáveis com a opção ligada.")
    if marked[0].get("pool") and stable:
        modes = " e ".join(name for name, data in (("Base", base), (variant, enabled)) if data)
        print(f"Reuso de argumentos ligado em {modes}.")
    if variant == "Estado":
        print(f"Argumentos repetidos evitados {sum(r['args_saved'] for r in enabled)}. "
              f"Configurações de pipeline evitadas {sum(r['pipelines_saved'] for r in enabled)}.")
    describe("Base", base)
    describe(variant, enabled)
    if enabled and not total:
        print(f"{variant} sem efeito registrado nas janelas estáveis. Verifique o perfil.")
        return
    if not any(r["settling"] or not r["active"] for r in marked):
        return
    rejected = []
    matched = list(pairs(stable, rejected))
    describe_cpu(stable, matched)
    if not matched:
        if variant == "SemAntiLag":
            print("Sem pares válidos de Anti-Lag 2. Confira os ticks do driver e mantenha a câmera fixa na rua.")
        elif variant == "Objetos":
            print("Sem pares confirmados com a mesma resolução e pelo menos 3.500 desenhos na Base.")
        elif variant == "Pipeline":
            print("Sem pares confirmados na mesma resolução com até 5% de diferença nos desenhos.")
            if rejected:
                change, left, right = min(rejected)
                print(f"{len(rejected)} combinações no mesmo ciclo, resolução e intervalo de tempo "
                      f"excederam 5%. A mais próxima passou de {left} para {right} desenhos ({change:.2%}).")
            else:
                print("Nenhuma combinação estável no mesmo ciclo e resolução com separação de 10 a 21 s.")
        else:
            print("Sem pares completos na mesma faixa de desenhos e resolução.")
        return
    if variant == "SemAntiLag" and len(matched) < 5:
        print("Poucos pares de Anti-Lag 2. Trate o resultado como preliminar.")
    if variant in ("Clamp", "Pipeline") and len(matched) < 5:
        print(f"Poucos pares de {variant}. Trate o resultado como preliminar.")
    gap = median(b["s"] - a["s"] for a, b in matched)
    criteria = ("na mesma resolução e posição do ciclo, Base com 3.500 desenhos ou mais"
                if variant == "Objetos" else "na mesma faixa de desenhos e resolução")
    if variant == "Pipeline":
        criteria = "na mesma resolução e ciclo, com até 5% de diferença nos desenhos"
    print(f"{pair_count(matched)} {criteria}. Separação mediana de {gap:.1f} s.")
    describe("Base par", [a for a, _ in matched])
    describe(f"{variant} par", [b for _, b in matched])
    if variant == "Objetos":
        if len(matched) < 5:
            print("Poucos pares de Objetos. Trate o resultado como preliminar.")
        draws = median((b["draws"] - a["draws"]) / a["draws"] for a, b in matched)
        faster = sum(b["ms"] < a["ms"] for a, b in matched)
        print(f"Variação mediana dos desenhos {draws:+.1%}. Objetos teve menor tempo por quadro em "
              f"{faster}/{len(matched)} pares.")
        print(f"Meta de 20 FPS nos pares. Base {sum(a['fps'] >= 20 for a, _ in matched)}/{len(matched)}, "
              f"Objetos {sum(b['fps'] >= 20 for _, b in matched)}/{len(matched)}.")
        print("As faixas de carga abaixo usam os desenhos da Base.")
        if len(matched) > 1:
            deltas = sorted(b["ms"] - a["ms"] for a, b in matched)
            print(f"Retirando um par por vez, a mediana varia de {median(deltas[:-1]):+.2f} "
                  f"a {median(deltas[1:]):+.2f} ms/quadro.")
    if variant in ("Reusar", "Envio", "Estado", "Prioridade", "SemAntiLag", "Clamp", "Pipeline"):
        faster = sum(b["ms"] < a["ms"] for a, b in matched)
        spread = median(abs(b["draws"] - a["draws"]) / a["draws"] for a, b in matched)
        print(f"{variant} teve menor tempo por quadro em {faster}/{len(matched)} pares. "
              f"A diferença absoluta de desenhos por quadro teve mediana de {spread:.1%} em relação à Base.")
        close = [(a, b) for a, b in matched if abs(b["draws"] - a["draws"]) <= a["draws"] * .05]
        if close and variant not in ("SemAntiLag", "Clamp", "Pipeline"):
            delta = median(b["ms"] - a["ms"] for a, b in close)
            print(f"Com variação de até 5% nos desenhos, {pair_count(close)} e mediana de {delta:+.2f} ms/quadro.")
    if variant == "Prioridade":
        describe_audio(matched)
    if variant == "SemAntiLag":
        before, after = (median(row["tick_ms"] for row in side) for side in zip(*matched))
        print(f"Tempo na rotina do Anti-Lag 2 por atualização, incluindo esperas. "
              f"Base {before:.3f} ms, SemAntiLag {after:.3f} ms. A latência de entrada não foi medida.")
    if variant == "Pipeline":
        describe_pipeline(matched)
    if variant in ("SemAntiLag", "Clamp", "Objetos", "Pipeline"):
        ready = [(a, b) for a, b in matched if checked_delivery(a) and checked_delivery(b)]
        if ready:
            change = median(b["delivery"][1] - a["delivery"][1] for a, b in ready)
            print(f"Lista pronta até chamada do jogo em {pair_count(ready)} com soma conferida. "
                  f"{variant} menos Base {change:+.2f} ms/quadro.")
        elif any("delivery" in row for pair in matched for row in pair):
            print("Os pares não têm duas medições conferidas do intervalo de lista pronta.")
    if variant in ("Estado", "Clamp", "Objetos", "Pipeline"):
        complete = [(a, b) for a, b in matched if "mesh_steps" in a and "mesh_steps" in b]
        if complete:
            print(f"Geometria na GPU em {pair_count(complete)} com as três etapas medidas. "
                  "Medianas das diferenças em ms por quadro, já incluídas na fila gráfica.")
            for i, label in enumerate(("Clamps", "Compute", "Desenhos")):
                diff = median(b["mesh_steps"][i] - a["mesh_steps"][i] for a, b in complete)
                print(f"{label:<12} {diff:+.3f}")
            print(f"{'Total':<12} {median(b['mesh'] - a['mesh'] for a, b in complete):+.3f}")
    if variant == "Envio" and all("frames" in r for pair in matched for r in pair):
        print("Tempo por etapa em ms/quadro. Medianas dos pares, com esperas incluídas.")
        print(f"{'Etapa':<14}{'Base':>10}{'Envio':>10}{'Diferença':>12}")
        costs = [(a["steps"] + (a["texture_ms"],), b["steps"] + (b["texture_ms"],)) for a, b in matched]
        for i, label in enumerate(SUBMIT_STEPS + ("Total",)):
            before = median(a[i] for a, _ in costs)
            after = median(b[i] for _, b in costs)
            diff = median(b[i] - a[i] for a, b in costs)
            print(f"{label:<14}{before:10.3f}{after:10.3f}{diff:+12.3f}")
    if variant == "Envio":
        print(f"Operações de mip nos pares, Base {sum(a['ops'] for a, _ in matched)} "
              f"e Envio {sum(b['ops'] for _, b in matched)}.")
    describe_tail(matched)
    for key, unit in (("fps", "FPS"), ("ms", "ms/quadro"), ("p95", "ms P95"), ("p99", "ms P99"),
                      ("longest", "ms no quadro mais longo"), ("variation", "ms no P95 da variação entre quadros"),
                      ("gfx", "ms na fila gráfica"),
                      ("late", "ms de envio pendente")):
        diff = [b[key] - a[key] for a, b in matched if key in a and key in b]
        if diff:
            count = "1 diferença" if len(diff) == 1 else f"{len(diff)} diferenças"
            print(f"{variant} menos Base, mediana de {count}, {median(diff):+.2f} {unit}.")


def _ceil_div(a, b):
    return (a + b - 1) // b


def percentile_nearest_rank(sorted_ms, num, den=None):
    """Nearest-rank percentile, integer rank = ceil(num/den * n).

    Legacy callers pass p as a percentage (99, 99.9); new code passes
    (num, den) = (99, 100), (999, 1000) so rank/k arithmetic is exact
    integer (csv helper section 7.2; float ceil is forbidden there).
    """
    if not sorted_ms:
        return 0.0
    if den is None:
        num, den = (999, 1000) if num == 99.9 else (int(num), 100)
    rank = min(max(_ceil_div(num * len(sorted_ms), den), 1), len(sorted_ms))
    return sorted_ms[rank - 1]


def worst_low(sorted_ms, den):
    """(fps, k, mean_ms): inverted mean of the slowest ceil(n/den).

    den=100 is the 1% low, den=1000 the 0.1% low. k always reported:
    a low resting on k<30 frames is screening, k<10 anecdote.
    """
    if not sorted_ms:
        return 0.0, 0, 0.0
    if den < 1:  # legacy fraction form
        den = round(1 / den)
    k = min(max(_ceil_div(len(sorted_ms), den), 1), len(sorted_ms))
    mean = sum(sorted_ms[-k:]) / k
    return (1000 / mean if mean > 0 else 0.0), k, mean


def _tail_status(k):
    return "claim" if k >= 30 else "screening" if k >= 10 else "anecdote"


def summarise_intervals(intervals_ms):
    """Pooled summary of one interval clock. Never pool clocks here:
    title frames, shown pictures and presents are separate streams."""
    xs = sorted(intervals_ms)
    n = len(xs)
    low1, k1, low1_mean = worst_low(xs, 100)
    low01, k01, low01_mean = worst_low(xs, 1000)
    p99 = percentile_nearest_rank(xs, 99, 100)
    p999 = percentile_nearest_rank(xs, 999, 1000)
    p50 = percentile_nearest_rank(xs, 1, 2)
    deltas = sorted(abs(b - a) for a, b in zip(intervals_ms, intervals_ms[1:]))
    total = sum(xs)
    return dict(
        n=n, mean_ms=total / n if n else 0.0,
        mean_fps=1000 * n / total if total > 0 else 0.0,
        p50=p50, p90=percentile_nearest_rank(xs, 9, 10),
        p95=percentile_nearest_rank(xs, 19, 20),
        p99=p99, p999=p999,
        max_ms=xs[-1] if xs else 0.0,
        over50=sum(x > 50 for x in xs),
        under8=sum(x < 8 for x in xs), over25=sum(x > 25 for x in xs),
        over2x_median=sum(x > 2 * p50 for x in xs) if n else 0,
        judder_median_ms=percentile_nearest_rank(deltas, 1, 2) if deltas else None,
        judder_p95_ms=percentile_nearest_rank(deltas, 19, 20) if deltas else None,
        n_judder=len(deltas),
        low1_fps=low1, low1_k=k1, low1_mean_ms=low1_mean,
        low1_status=_tail_status(k1),
        low01_fps=low01, low01_k=k01, low01_mean_ms=low01_mean,
        low01_status=_tail_status(k01),
        pct_low1_fps=1000 / p99 if p99 > 0 else 0.0,
        pct_low01_fps=1000 / p999 if p999 > 0 else 0.0)


def read_frame_csv(path):
    """Intervals (ms) from a LARP_DIAG_CSV / flight-recorder file.

    Comment lines (flight trigger headers) and repeated headers are
    skipped; zero intervals (first frame) are dropped.
    """
    intervals = []
    with path.open(newline="", encoding="utf-8", errors="replace") as stream:
        for row in csv.DictReader((l for l in stream if not l.startswith("#"))):
            try:
                us = float(row["interval_us"])
            except (KeyError, TypeError, ValueError):
                continue
            if us > 0:
                intervals.append(us / 1000)
    return intervals


def describe_frame_csv(path):
    """Print the pooled lows summary for one frame CSV; False if empty."""
    summary = summarise_intervals(read_frame_csv(path))
    if not summary["n"]:
        print("Nenhum quadro no CSV.")
        return False
    print("SCREENING — legacy v0 CSV: segment/FG/manifest unknown, not claim-grade.")
    print("Quadros do título (intervalos entre presents; imagens geradas não entram).")
    print("Percentis nearest-rank; low = inverso da média dos k quadros mais lentos.")
    print(f"n={summary['n']} média {summary['mean_ms']:.2f} ms "
          f"({1000 / summary['mean_ms']:.1f} fps) p50 {summary['p50']:.1f} "
          f"p95 {summary['p95']:.1f} p99 {summary['p99']:.1f} "
          f"p99.9 {summary['p999']:.1f} máx {summary['max_ms']:.1f} "
          f"acima de 50 ms: {summary['over50']}")
    print(f"1% low {summary['low1_fps']:.1f} fps (k={summary['low1_k']}, {summary['low1_status']}); "
          f"0,1% low {summary['low01_fps']:.1f} fps (k={summary['low01_k']}, {summary['low01_status']}); "
          f"1000/p99 {summary['pct_low1_fps']:.1f} fps (outra definição)")
    if summary["n"] < 3000:
        print("Amostra pequena: p99/1% low pede n>=3000; 0,1% pede n>=30000.")
    elif summary["n"] < 30000:
        print("0,1% low ainda é triagem: pede n>=30000 para afirmação.")
    return True


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("logs", type=Path, nargs="*", help="Pastas das rodadas ou arquivos de log.")
    ap.add_argument("--objetos", action="store_true", help="Exigir uma rodada com a comparação de objetos pequenos.")
    ap.add_argument("--de", type=float, default=0, help="Início em segundos desde o primeiro registro UTC.")
    ap.add_argument("--ate", type=float, default=math.inf, help="Fim exclusivo em segundos.")
    ap.add_argument("--marcas-completas", action="store_true",
                    help="Exigir marcas completas de GPU na janela atual e, com --min-desenhos > 0, na anterior.")
    ap.add_argument("--min-desenhos", type=int, default=0,
                    help="Mínimo de desenhos por quadro na amostra atual e na anterior para excluir transições.")
    args = ap.parse_args()
    if not 0 <= args.de < args.ate:
        ap.error("Use 0 <= de < ate.")
    if args.min_desenhos < 0:
        ap.error("Use --min-desenhos >= 0.")
    logs = args.logs or [Path(os.environ.get("LOCALAPPDATA", ".")) / "larp/logs/play.log"]
    print("Medianas por janela. Tempos em ms. P90 das médias das janelas. Folga mínima em MB.")
    print("P95 e P99 mostram a mediana dos percentis de cada janela entre apresentações.")
    print("A gravação pode ocorrer em paralelo com a GPU. Campos sem medição aparecem como traço.")
    print("Mesh já faz parte da fila gráfica. Pendente e enviada são lacunas antes e depois do envio.")
    failed = False
    for path in logs:
        if path.is_dir():
            path = path / "play.log"
        print(f"\n{path}")
        if path.suffix.lower() == ".csv":
            try:
                if not describe_frame_csv(path):
                    failed = True
            except OSError as err:
                print(err)
                failed = True
            continue
        try:
            rows = select_windows(read_log(path), args.min_desenhos, args.marcas_completas,
                                  args.de, args.ate)
        except OSError as err:
            print(err)
            failed = True
            continue
        if not rows:
            print("Nenhuma janela compatível com os filtros.")
            failed = True
            continue
        if args.objetos and not any(r.get("variant") == "Objetos" for r in rows):
            print("O jogo não registrou a comparação de objetos. Confira o executável e as configurações ao vivo.")
            failed = True
            continue
        describe_timing(rows)
        for render, output in dict.fromkeys(r["resolution"] for r in rows if "resolution" in r):
            print(f"Resolução interna {render}, saída {output} (DLSS).")
        gfx = [r for r in rows if "gfx" in r]
        if gfx:
            within = [r for r in gfx if r["gfx"] <= 50 and "frames" in r]
            print(f"Fila gráfica acima de 50 ms em {sum(r['gfx'] > 50 for r in gfx)}/{len(gfx)} janelas medidas.")
            measured = [r for r in rows if "frames" in r]
            if measured:
                print(f"FPS base de pelo menos 20 em {sum(r['fps'] >= 20 for r in measured)}/{len(measured)} janelas.")
            if within:
                print(f"Com a fila gráfica em até 50 ms, o quadro ainda excedeu 50 ms em "
                      f"{sum(r['ms'] > 50 for r in within)}/{len(within)} janelas.")
        print(f"{len(rows)} janelas entre {rows[0]['s']:.1f} e {rows[-1]['s']:.1f} s. "
              f"Fila gráfica em {len(gfx)}, "
              f"envio pendente em {sum('late' in r for r in rows)}, "
              f"gravação em {sum('record' in r for r in rows)}, "
              f"VRAM em {sum('room' in r for r in rows)}.")
        print(f"{'Desenhos':<13}" + "".join(f"{s:>9}" for s in
              ("N", "Des./q", "FPS base", "Quadro", "P90", "P95", "P99", "Gráfica", "Mesh", "Compute", "Pendente", "Enviada", "Gravação", "Folga")))
        describe("Todas", rows)
        for low, high in BANDS:
            label = f"{low}+" if math.isinf(high) else f"{low}-{high-1}"
            describe(label, [r for r in rows if low <= r["draws"] < high])
        describe_groups(rows)
        if not any(r.get("variant") in ("SemAntiLag", "Clamp", "Objetos", "Pipeline") for r in rows):
            describe_delivery(rows)
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
