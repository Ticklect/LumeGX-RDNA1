import tempfile
import unittest
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path

from comparar_fps import describe_cpu, describe_delivery, describe_groups, describe_timing, pairs, read_log, select_windows, sustained


class TestCompararFps(unittest.TestCase):
    def test_janela_inteira_e_cpu_por_funcao(self):
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder) / "play.log"
            log.write_text(
                "2026-12-13T12:00:05Z 20.0 fps, 50.0 ms/frame test, 5200 draws/frame; fps window 100 frames in 5001.000 ms\n"
                "2026-12-13T12:00:05Z thread cpu window: frames=100 ms/frame process:221.0,record:2.0,record:3.0,submit:10.0\n"
                "2026-12-13T12:00:10Z 21 fps, 47.6 ms/frame test, 5000 draws/frame; fps window 105 frames in 5000.000 ms\n"
                "2026-12-13T12:00:10Z thread cpu window: frames=100 ms/frame process:999.0\n", encoding="utf-8")
            rows = list(read_log(log))
        self.assertLess(rows[0]["fps"], 20)
        self.assertAlmostEqual(rows[0]["ms"], 50.01)
        self.assertNotIn("cpu", rows[1])
        with redirect_stdout(StringIO()) as out:
            describe_timing(rows)
            describe_cpu(rows)
        self.assertIn("205 quadros", out.getvalue())
        self.assertRegex(out.getvalue(), r"Gravação\s+1\s+5.00\s+3.00")
        self.assertNotIn("Atualização", out.getvalue())

    def test_estimativa_antiga_usa_vizinha_antes_do_filtro_e_exclui_pausas(self):
        lines = []
        for second in (0, 5, 20):
            stamp = f"2026-12-13T12:00:{second:02d}Z "
            lines.append(stamp + "times between title presents over 95 intervals (nearest-rank percentiles, this window only; "
                "lows need a pooled capture): shortest 40.0 ms, median 50.0, 95th percentile 60, 99th 70, longest 80.0;\n")
            lines.append(stamp + "17 fps, 58.8 ms/frame test, 4300 draws/frame\n")
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder) / "play.log"
            log.write_text("".join(lines), encoding="utf-8")
            rows = list(sustained(read_log(log), 3500))
        self.assertEqual(rows[0]["estimated_fps"], 19)
        self.assertEqual(rows[0]["fps"], 17)
        self.assertNotIn("estimated_fps", rows[1])
        with redirect_stdout(StringIO()) as out:
            describe_timing(rows)
        self.assertIn("19.00 FPS", out.getvalue())

    def test_motivo_sem_par_e_limite_de_cinco_por_cento(self):
        rows = self.pipeline_log()
        rows[1]["draws"] = rows[2]["draws"] = 4131
        rows[4]["draws"] = rows[5]["draws"] = 4343
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows)
        self.assertIn("4 combinações", out.getvalue())
        self.assertIn("5.13%", out.getvalue())
        self.assertFalse(list(pairs(rows)))
        rows[1]["draws"], rows[4]["draws"] = 5000, 5250
        self.assertEqual(len(list(pairs(rows))), 1)

    def pipeline_log(self, mixed=False, invalid=False):
        lines = ["2026-12-13T12:00:00Z DLSS: feature made render=1120x624 output=1920x1080\n"]
        for i, draws in enumerate((5540, 5480, 6200, 5900, 6210, 5510)):
            active = i >= 3
            stamp = f"2026-12-13T12:00:{i * 5:02d}Z "
            lines.extend(stamp + text + "\n" for text in [
                f"18 fps, {56 - int(active)} ms/frame test, {draws} draws/frame; dropped per frame: "
                f"1 without a host pipeline (0 being made), {510 + int(i == 5)} indirect executions",
                f"mesh pool window {i}: reuse=true settling=false pairs_reused=7",
                f"mesh binds window {i}: skip={str(not mixed).lower()} settling=false args_saved=4 pipelines_saved=2",
                f"mesh pipeline window {i}: defer={str(active).lower()} settling={str(i % 3 == 0).lower()} "
                f"immediate={int(not active or invalid)} deferred={10 if active else 0} missing=0",
            ])
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder) / "play.log"
            log.write_text("".join(lines), encoding="utf-8")
            return list(read_log(log))

    def test_pipeline_pares_proximos_mesmo_cruzando_faixa_e_descartes(self):
        rows = self.pipeline_log()
        self.assertEqual([(a["window"], b["window"]) for a, b in pairs(rows)], [(1, 5), (2, 4)])
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows)
        self.assertIn("20 registros, 40 configurações antecipadas evitadas", out.getvalue())
        self.assertIn("Execuções indiretas +0.5, mais descartes em 1/2", out.getvalue())
        self.assertIn("Sem aumento de descartes nem falha de clamp, 1 par", out.getvalue())
        self.assertIn("Pipeline menos Base, mediana de 2 diferenças, -1.00 ms/quadro", out.getvalue())
        rows[4]["missing"] = 1
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows)
        self.assertIn("Nenhum par confirmado sem aumento de descartes", out.getvalue())

    def test_pipeline_exclui_misturas_pausas_e_carga_diferente(self):
        self.assertFalse(list(pairs(self.pipeline_log(mixed=True))))
        self.assertFalse(list(pairs(self.pipeline_log(invalid=True))))
        rows = self.pipeline_log()
        rows[4]["draws"] = 6700
        rows[5]["s"] = 70
        self.assertFalse(list(pairs(rows)))

    def objects_log(self):
        lines = ["2026-12-13T12:00:00Z DLSS: feature made render=1120x624 output=1920x1080\n"]
        for i in range(6):
            raised = i >= 3
            stamp = f"2026-12-13T12:00:{i * 5:02d}Z "
            lines.extend(stamp + text + "\n" for text in [
                f"{21 if raised else 18} fps, {48 if raised else 56} ms/frame test, "
                f"{4800 if raised else 6000} draws/frame",
                f"mesh pool window {i}: reuse=true settling=false pairs_reused=7",
                f"mesh binds window {i}: skip=true settling=false args_saved=4 pipelines_saved=2",
                f"small cull window {i}: raised={str(raised).lower()} valid={str(i % 3 != 0).lower()} "
                "checks=90 base=0.375 high=2",
            ])
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder) / "play.log"
            log.write_text("".join(lines), encoding="utf-8")
            return list(read_log(log))

    def test_objetos_preserva_reducao_de_carga_e_compara_mesma_posicao(self):
        rows = self.objects_log()
        self.assertEqual([(a["window"], b["window"]) for a, b in pairs(rows)], [(1, 4), (2, 5)])
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows)
        self.assertIn("na Base 0.375, em Objetos 2", out.getvalue())
        self.assertIn("Variação mediana dos desenhos -20.0%", out.getvalue())
        self.assertIn("Base 0/2, Objetos 2/2", out.getvalue())
        self.assertIn("Objetos menos Base, mediana de 2 diferenças, -8.00 ms/quadro", out.getvalue())
        self.assertIn("Retirando um par por vez, a mediana varia de -8.00 a -8.00", out.getvalue())

    def test_objetos_exclui_pausa_resolucao_mudanca_de_limite_e_base_leve(self):
        for change in (dict(s=60), dict(levels=(1, 4)), dict(resolution=("a","b")), dict(settling=True)):
            rows = self.objects_log()
            rows[1]["draws"] = 3499
            rows[5].update(change)
            self.assertFalse(list(pairs(rows)))

    def clamp_log(self, fixed=True):
        lines = ["2026-12-12T12:00:00Z DLSS: feature made render=1120x624 output=1920x1080\n"]
        for n, draws in enumerate([4100, 4000, 4800, 4700, 4810, 4020]):
            active = n >= 3
            stamp = f"2026-12-12T12:00:{5 * n:02d}Z "
            lines.extend(stamp + text + "\n" for text in [
                f"18 fps, {56 - int(active)} ms/frame test, {draws} draws/frame",
                f"mesh pool window {n}: reuse=true settling=false pairs_reused=7",
                f"mesh binds window {n}: skip={str(fixed).lower()} settling=false args_saved=4 pipelines_saved=2",
                f"mesh clamp window {n}: reuse={str(active).lower()} settling={str(n % 3 == 0).lower()} "
                f"records={10 if active else 0}",
            ])
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder) / "play.log"
            log.write_text("".join(lines), encoding="utf-8")
            return list(read_log(log))

    def test_clamp_pareia_carga_sem_duplicar_janelas(self):
        rows = self.clamp_log()
        self.assertEqual([(a["window"], b["window"]) for a, b in pairs(rows)], [(1, 5), (2, 4)])
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows)
        self.assertIn("20 registros com reuso, 80 chamadas", out.getvalue())
        self.assertIn("Clamp menos Base, mediana de 2 diferenças, -1.00 ms/quadro", out.getvalue())
        rows[2].update(draws=4020, ms=95)
        self.assertEqual([(a["window"], b["window"]) for a, b in pairs(rows)], [(2, 5)])

    def test_clamp_exclui_modo_misto_falha_de_contagem_e_pausa(self):
        rows = self.clamp_log()
        rows[4]["records"] = 0
        rows[5]["s"] += 20
        self.assertFalse(list(pairs(rows)))
        self.assertFalse(list(pairs(self.clamp_log(False))))

    def anti_lag_log(self, invalid=(), mixed=False):
        lines = ["2026-12-12T12:00:00Z DLSS: feature made render=1120x624 output=1920x1080\n"]
        for n in range(6):
            off = n >= 3
            ready = 3 if off else 5
            stamp = f"2026-12-12T12:00:{n * 5:02d}Z "
            lines.extend(stamp + text + "\n" for text in [
                f"18 fps, {56 - int(off)} ms/frame test, 4000 draws/frame",
                f"graphics pending ms/frame: pre_close=0.0000 ready={ready}.0000 queue=0.0000 "
                "sweep_lock=0.0000 prepare=0.0000 textures=0.0000 tail=0.0000 unknown=0.0000",
                "the card's time by what ran: graphics queue 41 ms, 0 marks not taken; "
                f"between lists: a submission not yet sent {ready}.000 (2.0, 4.0)",
                f"mesh pool window {n}: reuse=true settling=false pairs_reused=4",
                f"mesh binds window {n}: skip={str(not mixed).lower()} settling=false args_saved=8 pipelines_saved=2",
                f"anti-lag window {n}: off={str(off).lower()} valid={str(n not in invalid).lower()} "
                f"ticks=90 tick_ms={0 if off else 2}.0010",
            ])
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder) / "play.log"
            log.write_text("".join(lines), encoding="utf-8")
            return list(read_log(log))

    def test_antilag_mesma_carga_com_entrega(self):
        rows = self.anti_lag_log()
        self.assertEqual([(a["window"], b["window"]) for a, b in pairs(rows)], [(1, 4), (2, 5)])
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows)
        report = out.getvalue()
        self.assertIn("Base 2.001 ms, SemAntiLag 0.001 ms", report)
        self.assertIn("SemAntiLag menos Base -2.00 ms/quadro", report)
        self.assertIn("SemAntiLag menos Base, mediana de 2 diferenças, -1.00 ms/quadro", report)

    def test_antilag_exclui_falha_pausa_mudanca_de_carga_e_estado_misto(self):
        rows = self.anti_lag_log(invalid=(4,))
        self.assertEqual(len(list(pairs(rows))), 1)
        rows[5]["draws"] = 4200
        self.assertEqual(len(list(pairs(rows))), 1)
        rows[5]["draws"] += 1
        self.assertFalse(list(pairs(rows)))
        rows[5].update(draws=4000, s=65)
        self.assertFalse(list(pairs(rows)))
        self.assertFalse(list(pairs(self.anti_lag_log(mixed=True))))

    def test_filtros_contam_exclusoes_sem_perder_contexto_anterior(self):
        rows = [dict(s=i, draws=n, gfx=40) for i, n in enumerate([1500, 2000, 86, 4000, 4000, 4000])]
        del rows[3]["gfx"]
        with redirect_stdout(StringIO()) as out:
            kept = select_windows(iter(rows), 1500, True, 1, 6)
        self.assertEqual(kept, [rows[1], rows[5]])
        self.assertIn("2/5 janelas", out.getvalue())
        self.assertIn("desenhos por quadro — 1", out.getvalue())
        self.assertIn("marcas incompletas — 1", out.getvalue())
        self.assertIn("anterior válida — 1", out.getvalue())

    def test_origens_e_motivos_conferidos_independentemente(self):
        lines = [
            "16 fps, 60 ms/frame test, 4800 draws/frame",
            "graphics pending ms/frame: pre_close=2.0000 ready=3.0000 queue=0.5000 "
            "sweep_lock=0.4000 prepare=0.6000 textures=1.5000 tail=1.0000 unknown=1.0000",
            "graphics pending sources ms/frame: main=3.0000 present=1.0000 ahead_graphics=2.0000 "
            "ahead_compute=4.0000 clock=0.1000 missing=0.0000 order=0.0000 before_present=0.3000 unlinked=0.6000",
            "the card's time by what ran: graphics queue 40 ms, 0 marks not taken; "
            "between lists: a submission not yet sent (compute queue) 27.000 (20.0, 17.0); "
            "between lists: a submission not yet sent 10.000 (3.0, 5.0)",
        ]
        with tempfile.TemporaryDirectory() as pasta:
            log = Path(pasta) / "play.log"
            log.write_text("".join(f"2026-12-12T12:00:{i:02d}Z {s}\n" for i, s in enumerate(lines)),
                           encoding="utf-8")
            row, = read_log(log)
        with redirect_stdout(StringIO()) as out:
            describe_delivery([row])
        self.assertIn("auxiliar de compute 4.000 ms", out.getvalue())
        self.assertIn("3.00 intervalos pendentes por quadro", out.getvalue())
        self.assertIn("observado no grupo — 5.00 ms", out.getvalue())
        self.assertIn("antes da apresentação 0.300 ms", out.getvalue())
        self.assertNotIn("início ausente", out.getvalue())
        for index in (0, 4):
            invalid = list(row["sources"])
            invalid[index] += 0.1
            with redirect_stdout(StringIO()) as out:
                describe_delivery([row, dict(row, sources=invalid)])
            self.assertIn("Somas compatíveis em 1/2", out.getvalue())
            self.assertNotIn("auxiliar de compute", out.getvalue())
            self.assertIn("10.00 ms pendentes", out.getvalue())

    def test_entrega_confere_soma_e_separa_as_janelas_da_gpu(self):
        linhas = []
        for ms, gfx, pending, lost in [(60, 40, 10, 0), (62, 52, 10, 0), (49, 48, 10, 0),
                                       (66, 43, 12, 0), (61, 40, 10, 2)]:
            linhas.extend([
                f"16 fps, {ms} ms/frame test, 4800 draws/frame",
                "graphics pending ms/frame: pre_close=2.0000 ready=3.0000 queue=0.5000 "
                "sweep_lock=0.4000 prepare=0.6000 textures=1.5000 tail=1.0000 unknown=1.0000",
                f"the card's time by what ran: graphics queue {gfx} ms, {lost} marks not taken; "
                f"between lists: a submission not yet sent {pending}.000 (3.0, 5.0)",
            ])
        with tempfile.TemporaryDirectory() as pasta:
            log = Path(pasta) / "play.log"
            log.write_text("".join(f"2026-12-12T12:00:{i:02d}Z {s}\n" for i, s in enumerate(linhas)),
                           encoding="utf-8")
            rows = list(read_log(log))
        with redirect_stdout(StringIO()) as out:
            describe_delivery(rows)
        report = out.getvalue()
        self.assertIn("3/5 janelas", report)
        self.assertIn("não registrou a origem", report)
        self.assertEqual(report.count("10.00 ms pendentes"), 3)
        self.assertIn("Quadro acima de 50 ms com fila gráfica até 50 ms", report)
        self.assertRegex(report, r"Lista pronta até chamada do jogo\s+3.00 ms\s+30.0%")
        self.assertRegex(report, r"Sem atribuição\s+1.00 ms\s+10.0%")

    def test_entrega_sem_total_ou_sem_marcas_nao_inventa_esperas(self):
        with redirect_stdout(StringIO()) as out:
            describe_delivery([{"delivery": (0,) * 8, "gfx": 40}, {"delivery": (1,) * 8, "late": 8}])
        self.assertIn("0/2 janelas", out.getvalue())
        self.assertNotIn("pendentes por quadro", out.getvalue())

    def priority_log(self, states, missing=(), pause=None, mixed=False):
        lines = []
        for i, active in enumerate(states):
            if i in missing:
                continue
            sec = i * 5 + (12 if pause is not None and i >= pause else 0)
            stamp = f"2026-12-12T12:{sec // 60:02d}:{sec % 60:02d}Z "
            lines.extend(stamp + line + "\n" for line in [
                f"times between presents over 70 frames: 95th percentile 80, 99th {90 + active}, "
                f"longest {105 + active}; change from one to the next: median 5 ms, 95th percentile {25 - active},",
                f"14 fps, {70 - active} ms/frame test, 8000 draws/frame",
                f"frame threads window: {'on' if active else 'off'} (frame); audio dsp commands 100 in 40 ms "
                f"(longest 8.0 ms, 2 over 5 ms); xma passes 50, slow(>=4 ms) 4, late(>10 ms gap) {active}, dry blocks 2",
                f"mesh pool window {i}: reuse=true settling=false pairs_reused=100",
                f"mesh binds window {i}: skip={'false' if mixed and i == 1 else 'true'} "
                "settling=false args_saved=250 pipelines_saved=30",
            ])
        with tempfile.TemporaryDirectory() as pasta:
            log = Path(pasta) / "play.log"
            log.write_text("".join(lines), encoding="utf-8")
            return list(read_log(log))

    def test_prioridade_usa_mudanca_real_e_nao_modulo_da_janela(self):
        rows = self.priority_log([0]*4 + [1]*3 + [0]*3 + [1]*3)
        self.assertEqual([(a["window"], b["window"]) for a, b in pairs(rows)],
                         [(1, 5), (2, 6), (8, 11), (9, 12)])
        self.assertEqual(len(list(pairs([r for r in rows if r["window"] != 5]))), 3)
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows)
        report = out.getvalue()
        self.assertIn("Prioridade menos Base, mediana de 4 diferenças, -1.00 ms/quadro", report)
        self.assertIn("P99 maior em 4/4", report)
        self.assertIn("+1.00 ms P99", report)
        self.assertIn("-1.00 ms no P95 da variação", report)
        self.assertIn("intervalos XMA acima de 10 ms em 2.00%", report)
        self.assertIn("aumentou em 4/4", report)
        self.assertIn("blocos sem dados 8", report)

    def test_pausa_perda_e_alternancia_simultanea(self):
        states = [0]*3 + [1]*3 + [0]*3 + [1]*3
        for rows in (self.priority_log(states, missing=(3,)), self.priority_log(states, pause=3)):
            self.assertEqual([(a["window"], b["window"]) for a, b in pairs(rows)], [(7, 10), (8, 11)])
        with redirect_stdout(StringIO()) as out:
            describe_groups(self.priority_log(states, mixed=True))
        self.assertIn("Experimentos misturados", out.getvalue())

    def test_estado_com_reuso_fixo_e_etapas_parciais(self):
        linhas = []
        for i in range(6):
            ligado = i >= 3
            linhas.extend([
                "16 fps, 62 ms/frame test, 6000 draws/frame",
                "the card's time by what ran: graphics queue 52 ms, 0.0 marks not taken; "
                "layer: mesh records batch, clamps 1.0 (1); layer: mesh records batch, compute "
                + ("7.5" if ligado else "8.0") + " (1)"
                + ("" if i == 4 else "; layer: mesh records batch, draws 6.5 (1)"),
                f"mesh pool window {i}: reuse=true settling=false pairs_reused=400",
                f"mesh binds window {i}: skip={str(ligado).lower()} settling={str(i % 3 == 0).lower()} "
                f"args_saved={100 if ligado else 0} pipelines_saved={5 if ligado else 0}",
            ])
        with tempfile.TemporaryDirectory() as pasta:
            log = Path(pasta) / "play.log"
            log.write_text("".join(f"2026-12-12T12:00:{i:02d}Z {s}\n" for i, s in enumerate(linhas)),
                           encoding="utf-8")
            rows = list(read_log(log))
        self.assertNotIn("mesh", rows[4])
        self.assertEqual(rows[5]["mesh_steps"], (1, 7.5, 6.5))
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows)
        report = out.getvalue()
        self.assertIn("210 chamadas de estado evitadas", report)
        self.assertIn("ligado em Base e Estado", report)
        self.assertIn("Estado menos Base, mediana de 2 diferenças", report)
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows[4:])
        self.assertIn("ligado em Estado.", out.getvalue())
        self.assertRegex(report, r"Compute\s+-0\.500")
        self.assertRegex(report, r"Total\s+-0\.500")

    def test_envio_com_reuso_fixo_e_tempos_por_etapa(self):
        linhas = []
        for i in range(6):
            ligado = i >= 3
            linhas.extend([
                f"16 fps, {61 - int(ligado)} ms/frame test, {5700 if i == 4 else 6200} draws/frame; "
                f"fps window 84 frames in {5040 if ligado else 5124}.000 ms",
                f"mesh pool window {i}: reuse=true settling=false pairs_reused=500",
                f"texture submit window {i}: fast={str(ligado).lower()} settling={str(i % 3 == 0).lower()} "
                f"submits=11 ops=10 ms/frame mips={1 if ligado else 2}.0000 queue=0.2000 drain=0.3000 "
                "slots=0.4000 buffers=0.1000",
            ])
        with tempfile.TemporaryDirectory() as pasta:
            log = Path(pasta) / "play.log"
            log.write_text("".join(f"2026-12-12T12:00:{i:02d}Z {s}\n" for i, s in enumerate(linhas)),
                           encoding="utf-8")
            rows = list(read_log(log))
        self.assertAlmostEqual(rows[4]["texture_ms"], 2)
        self.assertEqual(len(list(pairs(rows))), 2)
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows)
        report = out.getvalue()
        self.assertIn("22 envios medidos", report)
        self.assertIn("ligado em Base e Envio", report)
        self.assertRegex(report, r"Total\s+3.000\s+2.000\s+-1.000")
        self.assertIn("Base 20 e Envio 20", report)
        self.assertIn("até 5% nos desenhos, 1 par", report)
        for row in rows:
            del row["frames"]
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows)
        self.assertNotIn("Total", out.getvalue())
        self.assertIn("Base 20 e Envio 20", out.getvalue())
        rows[1]["pool"] = False
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows)
        self.assertIn("Experimentos misturados", out.getvalue())

    def test_reuso_independente_do_agrupamento(self):
        linhas = []
        for i in range(6):
            ligado = i >= 3
            linhas.extend([
                f"{16 + int(ligado)} fps, {62 - 3 * int(ligado)} ms/frame test, 5020 draws/frame",
                f"mesh pool window {i}: reuse={str(ligado).lower()} settling={str(i % 3 == 0).lower()} "
                f"pairs_reused={100 if ligado else 0}",
            ])
        with tempfile.TemporaryDirectory() as pasta:
            log = Path(pasta) / "play.log"
            log.write_text("".join(f"2026-12-12T12:00:{i:02d}Z {s}\n" for i, s in enumerate(linhas)),
                           encoding="utf-8")
            rows = list(read_log(log))
            with log.open("a", encoding="utf-8") as f:
                f.write("2026-12-12T12:00:12Z mesh draw window 5: grouped=true settling=false calls_saved=99\n")
            misto = list(read_log(log))
        self.assertEqual(list(pairs(rows)), [(rows[1], rows[4]), (rows[2], rows[5])])
        with redirect_stdout(StringIO()) as out:
            describe_groups(rows)
        self.assertIn("200 pares de vetores reaproveitados", out.getvalue())
        self.assertIn("tempo por quadro em 2/2 pares", out.getvalue())
        self.assertIn("Reusar menos Base, mediana de 2 diferenças, -3.00 ms/quadro", out.getvalue())
        self.assertNotIn("Agrupar", out.getvalue())
        with redirect_stdout(StringIO()) as out:
            describe_groups(misto)
        self.assertIn("Experimentos misturados", out.getvalue())
        self.assertNotIn("menos Base", out.getvalue())

    def test_pares_de_janelas_e_contadores(self):
        linhas = [
            "mesh draw grouping sample: 120.00 calls/frame, 60.00 candidates/frame, scan 0.015 ms/frame, ExecuteIndirect 0.220 ms/frame",
        ]
        for i in range(12):
            grouped = i % 6 >= 3
            linhas.extend([
                "15.3 fps, 65.2 ms/frame test, 5654 draws/frame",
                f"mesh draw window {i}: grouped={str(grouped).lower()} settling={str(i % 3 == 0).lower()} "
                f"calls_saved={12 if grouped else 0}",
            ])
        with tempfile.TemporaryDirectory() as pasta:
            log = Path(pasta) / "play.log"
            log.write_text("".join(f"2026-12-12T12:00:{i:02d}Z {s}\n" for i, s in enumerate(linhas)),
                           encoding="utf-8")
            rows = list(read_log(log))
        self.assertEqual(rows[0]["samples"], [(120, 60, 0.015, 0.22)])
        self.assertNotIn("samples", rows[1])
        self.assertEqual(rows[4]["saved"], 12)
        self.assertEqual([(a["window"], b["window"]) for a, b in pairs(rows)],
                         [(1, 4), (2, 5), (7, 10), (8, 11)])
        rows[4]["draws"] = 4200
        rows[5]["resolution"] = ("1280x720", "1920x1080")
        rows[10]["settling"] = True
        self.assertEqual(list(pairs(rows)), [(rows[8], rows[11])])
        self.assertEqual(list(pairs(rows[:-1])), [])

    def test_transicoes_e_marcas_perdidas(self):
        menu = dict(draws=9, gfx=1)
        rua = dict(draws=1500, gfx=49)
        perdida = dict(draws=5000, incomplete=True)
        dados = [menu, rua, rua, perdida, rua, rua, menu, rua]
        self.assertEqual(list(sustained(dados, 1500, True)), [rua, rua])
        self.assertEqual(list(sustained(dados, 1500)), [rua, perdida, rua, rua])
        self.assertEqual(list(sustained(dados, 0, True)), [r for r in dados if r != perdida])
        self.assertEqual(list(sustained(dados, 0)), dados)

    def test_resolucao_e_marcas_da_janela(self):
        fps = "15.3 fps, 65.2 ms/frame test, 5654 draws/frame"
        gpu = "the card's time by what ran: graphics queue 49.13 ms, {} marks not taken"
        linhas = [
            "DLSS: feature made \x1b[3mrender\x1b[0m=1280x720 output=1920x1080",
            fps, gpu.format("0.0"),
            "DLSS: feature made render=1120x624 output=1920x1080",
            fps, gpu.format("1.0"),
            fps, gpu.format("0.0"),
        ]
        with tempfile.TemporaryDirectory() as pasta:
            log = Path(pasta) / "play.log"
            log.write_text("".join(f"2026-12-12T12:00:{i:02d}Z {s}\n" for i, s in enumerate(linhas)),
                           encoding="utf-8")
            a, b, c = read_log(log)
        self.assertEqual(a["resolution"], ("1280x720", "1920x1080"))
        self.assertEqual(a["gfx"], 49.13)
        self.assertNotIn("gfx", b)
        self.assertTrue(b["incomplete"])
        self.assertEqual(c["resolution"], ("1120x624", "1920x1080"))
        self.assertEqual(list(sustained([a, b, c], 1500, True)), [])


class TestDiagCsv(unittest.TestCase):
    def test_percentis_e_lows_definicoes(self):
        from comparar_fps import summarise_intervals
        # 990 quadros de 10 ms, 9 de 50 ms, 1 de 200 ms (como o teste Rust).
        s = summarise_intervals([10.0] * 990 + [50.0] * 9 + [200.0])
        self.assertEqual((s["n"], s["p50"], s["p95"], s["p99"]), (1000, 10.0, 10.0, 10.0))
        self.assertEqual(s["p999"], 50.0)
        self.assertEqual(s["low1_k"], 10)
        self.assertAlmostEqual(s["low1_fps"], 1000 / 65)
        self.assertEqual((s["low01_k"], s["low01_fps"]), (1, 5.0))
        self.assertEqual(s["over50"], 1)

    def test_csv_e_diag5s_preenchem_frames(self):
        from comparar_fps import read_frame_csv
        with tempfile.TemporaryDirectory() as folder:
            csv_path = Path(folder) / "frames.csv"
            csv_path.write_text(
                "# flight trigger_frame=9 dumps=1\n"
                "frame,t_us,interval_us,draws,dropped_no_host,dropped_indirect,gen_shown,queue_waiting,making_now\n"
                "1,0,0,5,0,0,0,0,0\n2,16700,16700,5,0,0,0,0,0\n", encoding="utf-8")
            self.assertEqual(read_frame_csv(csv_path), [16.7])
            log = Path(folder) / "play.log"
            log.write_text(
                "2026-12-13T12:00:05Z 16.0 fps, 62.5 ms/frame test, 6400 draws/frame; "
                "dropped per frame: 5 without a host pipeline (0 being made), 620 indirect executions\n"
                "2026-12-13T12:00:05Z diag5s frames=80 title_ms n=79 p50=60.0 p95=100.0 p99=117.0 "
                "p99.9=156.0 max=200.0 over50=59 low1_fps=8.6(k=1) low0.1_fps=6.4(k=1) pct_low1_fps=8.5\n",
                encoding="utf-8")
            rows = list(read_log(log))
        self.assertEqual(rows[0]["frames"], 80)
        self.assertEqual((rows[0]["p95"], rows[0]["p99"], rows[0]["low1_k"]), (100.0, 117.0, 1))


class TestCsvVectors(unittest.TestCase):
    """csv helper section 9 vectors T2-T8, T10, T11 (integer ranks)."""

    def s(self, xs):
        from comparar_fps import summarise_intervals
        return summarise_intervals(xs)

    def test_t2_single(self):
        r = self.s([20.0])
        self.assertEqual((r["n"], r["mean_fps"], r["p999"], r["low1_k"]), (1, 50.0, 20.0, 1))
        self.assertIsNone(r["judder_median_ms"])
        self.assertEqual(r["low1_status"], "anecdote")

    def test_t3_constant(self):
        r = self.s([20.0] * 10)
        self.assertEqual((r["p50"], r["low1_fps"], r["n_judder"], r["judder_p95_ms"]),
                         (20.0, 50.0, 9, 0.0))

    def test_t4_hitch(self):
        r = self.s([10.0] * 99 + [1000.0])
        self.assertAlmostEqual(r["mean_fps"], 50.251256, places=6)
        self.assertEqual((r["p99"], r["p999"], r["low1_fps"], r["pct_low1_fps"]),
                         (10.0, 1000.0, 1.0, 100.0))

    def test_t5_even_median(self):
        r = self.s([10.0, 20.0, 30.0, 40.0])
        self.assertEqual((r["p50"], r["over25"], r["low1_fps"]), (20.0, 2, 25.0))

    def test_t6_ties(self):
        r = self.s([5.0] * 50 + [15.0] * 50)
        self.assertEqual((r["p50"], r["under8"]), (5.0, 50))
        self.assertAlmostEqual(r["low1_fps"], 66.666667, places=6)

    def test_t7_shown_bunching_separate(self):
        title = self.s([60.0] * 100)
        shown = self.s([2.0, 2.0, 56.0] * 100)
        self.assertAlmostEqual(title["low1_fps"], 16.666667, places=6)
        self.assertEqual((shown["n"], shown["p50"], shown["under8"], shown["over25"]),
                         (300, 2.0, 200, 100))
        self.assertEqual((shown["low1_k"], shown["judder_median_ms"]), (3, 54.0))

    def test_t8_rank_exactness(self):
        r = self.s([10.0] * 990 + [20.0] * 9 + [100.0])
        self.assertEqual((r["p99"], r["p999"], r["max_ms"]), (10.0, 20.0, 100.0))
        self.assertAlmostEqual(r["low1_fps"], 35.714286, places=6)
        self.assertEqual((r["low1_k"], r["low1_status"], r["low01_status"]),
                         (10, "screening", "anecdote"))

    def test_t10_one_to_hundred(self):
        r = self.s([float(i) for i in range(1, 101)])
        self.assertEqual((r["p50"], r["p99"], r["over50"], r["under8"], r["over25"]),
                         (50.0, 99.0, 50, 7, 75))

    def test_t11_k_governs_status(self):
        for n, k1, k01 in [(2999, 30, 3), (3000, 30, 3), (30000, 300, 30), (1001, 11, 2)]:
            r = self.s([20.0] * n)
            self.assertEqual((r["low1_k"], r["low01_k"]), (k1, k01), n)
        self.assertEqual(self.s([20.0] * 2999)["low1_status"], "claim")


if __name__ == "__main__":
    unittest.main()
