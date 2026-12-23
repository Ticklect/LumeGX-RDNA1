"""Regressions for the v1.0.11 review; synthetic data only. No GPU needed."""
import contextlib
import copy
import hashlib
import io
import json
from pathlib import Path
import struct
import sys
import tempfile
import unittest
import zlib

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE / "ab_automation")]
import iq_gate as iq
import ab_common as ab
import screenshot_diff as sd
import summarise


def run(fn, argv):
    out = io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
        code = fn(list(map(str, argv)))
    return code, out.getvalue()


class Quality(unittest.TestCase):
    def test_binary_pnm_big_endian_scale_and_maxval(self):
        for magic, channels in [(b"P5", 1), (b"P6", 3)]:
            for maxval in (1023, 65535):
                raw = magic + b"\n3 1\n" + str(maxval).encode() + b"\n" + b"".join(
                    struct.pack(">H", n) * channels for n in (0, (maxval+1)//2, maxval))
                a = iq.read_pnm(raw, "synthetic")
                self.assertEqual(a.rgb, bytes([0]*3 + [128]*3 + [255]*3))
                self.assertEqual(sd.decode_pnm(raw).pixels, bytes([0]*channels + [128]*channels + [255]*channels))
                self.assertTrue(iq.judge(iq.compare_images(a, a), None, iq.Gate(exact=True)))
                with self.assertRaises(ValueError):
                    iq.read_pnm(raw[:-1], "truncated")
                with self.assertRaises(ValueError):
                    sd.decode_pnm(raw[:-1])

    def test_opaque_implicit_alpha_and_grey_alpha(self):
        rgb = bytes([50]*3)
        for left in [iq.Image(1, 1, rgb), iq.Image(1, 1, rgb, bytes([255]))]:
            right = iq.Image(1, 1, rgb, bytes([0]))
            self.assertEqual(iq.judge(iq.compare_images(left, right), None, iq.Gate()), [])
            for exact in (False, True):
                m = iq.compare_images(left, right, include_alpha=True)
                self.assertEqual(m.alpha_max_diff, 255)
                self.assertTrue(iq.judge(m, None, iq.Gate(exact=exact)))
                self.assertFalse(iq.judge(iq.compare_images(left, left, include_alpha=True), None, iq.Gate(exact=exact)))
        a = sd.Image(1, 1, 3, rgb)
        for b in (sd.Image(1, 1, 4, rgb+b'\x00'), sd.Image(1, 1, 2, bytes([50,0]))):
            self.assertEqual(sd.judge_iq(sd.diff_images(a, b))[0], "FAIL")

    def test_secondary_png_transparency_keys_and_raw_palette_indices(self):
        def png(depth, colour, row, extras=()):
            def chunk(kind, body):
                return (struct.pack(">I", len(body)) + kind + body +
                        struct.pack(">I", zlib.crc32(kind + body)))
            return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(
                ">IIBBBBB", 2, 1, depth, colour, 0, 0, 0)) +
                b"".join(chunk(k, v) for k,v in extras) +
                chunk(b"IDAT", zlib.compress(b"\0" + row)) + chunk(b"IEND", b""))
        for depth, colour, row, key, alpha in [
                (1, 0, b"\x40", (1,), [255, 0]),
                (8, 2, bytes([1,2,3,1,2,4]), (1,2,3), [0, 255]),
                (16, 0, bytes([1,2,1,3]), (0x102,), [0, 255])]:
            a = sd.decode_png(png(depth, colour, row))
            b = sd.decode_png(png(depth, colour, row, [(b"tRNS", struct.pack(">"+"H"*len(key), *key))]))
            self.assertEqual(list(b.pixels[b.channels-1::b.channels]), alpha)
            self.assertEqual(sd.judge_iq(sd.diff_images(a, b))[0], "FAIL")
        pal = bytes([5,6,7,11,12,13])
        self.assertEqual(sd.decode_png(png(1, 3, b"\x40", [(b"PLTE", pal)])).pixels, pal)
        with self.assertRaises(ValueError):
            sd.decode_png(png(1, 3, b"\x40", [(b"PLTE", pal[:3])]))

    def test_secondary_gate_rejects_unrelated_size_floor(self):
        with tempfile.TemporaryDirectory() as d:
            a, f = (Path(d)/v for v in ("a.pgm","floor.pgm"))
            a.write_bytes(b"P5\n1 1\n255\n\0")
            f.write_bytes(b"P5\n2 1\n255\n\0\0")
            self.assertEqual(run(sd.main, [a,a,"--aa-a",f,"--aa-b",f])[0], 3)

    def test_burst_pairing_and_one_sided_extras(self):
        with tempfile.TemporaryDirectory() as tmp:
            a, b = (Path(tmp)/d for d in "AB"); a.mkdir(); b.mkdir()
            def put(folder, n, val):
                (folder/iq.capture_name(folder.name,"interior","marker","tierA",n,"pgm")).write_bytes(
                    b"P5\n1 1\n255\n" + bytes([val]))
            for d in [a,b]:
                put(d,1,255); put(d,2,100)
            args = ["burst",a,b,"--json"]
            code, out = run(iq.main,args)
            self.assertEqual(code,0,out)
            self.assertEqual(json.loads(out)["summary"]["frames"],2)
            receipt = json.loads(out)
            self.assertEqual(iq.verify_claim_receipt(receipt), ("burst", {("interior","tierA",1,1)}))
            receipt["per_frame"][1]["frame"] = "interior__elsewhere__tierA__2"
            with self.assertRaisesRegex(ValueError, "at least two frames"):
                iq.verify_claim_receipt(receipt)
            put(b,3,0)
            code, out = run(iq.main,args)
            self.assertEqual(code,1,out); self.assertIn("MISSING-IN-A",out)
            put(a,3,0); put(a,4,0)
            code, out = run(iq.main,args)
            self.assertEqual(code,1,out); self.assertIn("MISSING-IN-B",out)

    def test_alpha_option_is_honoured_by_every_subcommand(self):
        from test_iq_gate import make_png
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp); (base/"a").mkdir(); (base/"b").mkdir()
            paths={}
            for arm in ("A","B","AA"):
                p=base/iq.capture_name(arm,"interior","marker","tierA")
                p.write_bytes(make_png(1,1,bytes([40,40,40,0 if arm=="B" else 255]),color=6))
                if arm != "AA":
                    (base/arm.lower()/p.name).write_bytes(p.read_bytes())
                paths[arm]=p
            for cmd in (["compare",paths["A"],paths["B"]],["pair-dir",base],["burst",base/"a",base/"b"]):
                self.assertEqual(run(iq.main,cmd)[0],0)
                self.assertEqual(run(iq.main,cmd+["--include-alpha"])[0],1)


class Claims(unittest.TestCase):
    def test_present_and_generic_are_not_title_frames(self):
        for col in ["present_interval_ms","frame_ms","interval_ms","frametime_ms","ms","shown_interval_ms"]:
            with self.assertRaises(ValueError):
                ab.parse_block_text(col+"\n20\n","A","synthetic")
        self.assertEqual(ab.parse_block_text("present_interval_ms\n20\n","B","s","shown").intervals,[20.0])
        for v in ("nan","inf","0","-2","bad"):
            with self.assertRaises(ValueError):
                ab.parse_block_text("title_frame_ms\n"+v+"\n","A","s")

    def test_claim_rejects_relaxed_vague_or_falsely_labelled_receipts(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            def write(arm, value):
                path = folder / iq.capture_name(arm, "street-heavy", "town", "tierA", 1, "pgm")
                path.write_bytes(b"P5\n1 1\n255\n" + bytes([value]))
            write("A", 17); write("AA", 17); write("B", 238)
            cmd = ["pair-dir", folder, "--json"]
            code, out = run(iq.main, cmd)
            self.assertEqual(code, 1, out)
            code, out = run(iq.main, cmd + ["--max-excess-gt8", 100, "--max-exposure", 2000])
            self.assertEqual(code, 0, out)  # permitted as exploratory measurement ONLY
            relaxed = json.loads(out)
            with self.assertRaisesRegex(ValueError, "relaxed"):
                iq.verify_claim_receipt(relaxed)
            rfile = folder / "receipt.json"
            rfile.write_text(out)
            code, diag = run(summarise.main, ["--iq-report", rfile, "--block", "A=unused"])
            self.assertEqual(code, 3, diag)
            self.assertIn("relaxed", diag)
            write("B", 17)
            for flag in ([], ["--exact"], ["--include-alpha"], ["--max-excess-gt8", 0]):
                code, out = run(iq.main, cmd + flag)
                self.assertEqual(code, 0)
                valid = json.loads(out)
                self.assertEqual(iq.verify_claim_receipt(valid), ("pair-dir", {("street-heavy", "tierA", 1, 1)}))
            tampered = copy.deepcopy(relaxed)
            tampered["policy"] = valid["policy"]
            with self.assertRaisesRegex(ValueError, "measurements fail"):
                iq.verify_claim_receipt(tampered)
            for parts, replacement in [
                    (["pairs", 0, "size"], [2, 1]), (["schema"], "lumegx-iq-v3"), (["policy", "id"], "other"),
                    (["policy", "gate"], {}), (["policy", "gate", "exact"], 0),
                    (["policy", "gate", "max_exposure_pct"], float("nan")),
                    (["policy", "gate", "max_excess_gt8_pct"], float("inf")),
                    (["policy", "allow_no_aa"], True), (["policy", "threshold"], True),
                    (["pairs", 0, "aa_floor"], None),
                    (["pairs", 0, "metrics", "gt8_pct"], float("nan")),
                    (["pairs", 0, "metrics", "luminance_delta_pct"], False),
                    (["pairs", 0, "metrics", "pixels"], -1),
                    (["pairs", 0, "metrics", "mean_luminance_b"], 250),
                    (["pairs", 0, "metrics", "high_precision"], None),
                    (["pairs", 0, "metrics", "mean_rgb_a"], ["0", 0, 0])]:
                with self.subTest(parts=parts, replacement=replacement):
                    bad = copy.deepcopy(valid)
                    target = bad
                    for part in parts[:-1]:
                        target = target[part]
                    target[parts[-1]] = replacement
                    with self.assertRaises(ValueError):
                        iq.verify_claim_receipt(bad)
            for p in ("policy",):
                bad = copy.deepcopy(valid)
                del bad[p]
                with self.assertRaises(ValueError):
                    iq.verify_claim_receipt(bad)
            bad = copy.deepcopy(valid)
            del bad["pairs"][0]["metrics"]["high_precision"]
            with self.assertRaises(ValueError):
                iq.verify_claim_receipt(bad)

    def test_end_to_end_gated_claim_and_counterexamples(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp); pair=root/"pair"; pair.mkdir(); a=root/"A";a.mkdir(); b=root/"B";b.mkdir()
            for n in (1,2):
                for arm in ("A","B","AA"):
                    name=iq.capture_name(arm,"street-heavy","town","tierA",n,"pgm")
                    data=b"P5\n1 1\n255\n"+bytes([50*n])
                    (pair/name).write_bytes(data)
                    if arm!="AA": ((a if arm=="A" else b)/name).write_bytes(data)
            receipts=[]
            for label,args in [("static",["pair-dir",pair]),("burst",["burst",a,b])]:
                code,out=run(iq.main,args+["--json"]); self.assertEqual(code,0,out)
                path=root/(label+".json"); path.write_text(out);receipts.append(path)
            files=[]; ms=[]; baseargs=[]; manifests=[]
            columns="segment,title_frame_ms,draws,dropped_draws,dropped_indirect,audio_dry,vram_used_mb,vram_over_mb,shared_mb,run"
            for i,label in enumerate("ABBAABBA"):
                p=root/f"{i}.csv"
                p.write_text(columns+"\n"+(f"gameplay,{40 if label=='A' else 29},100,0,0,0,5000,0,0,{i}\n"*750))
                files.append(p);baseargs+=["--block",f"{label}={p}"]
                m={k:"fixed" for k in ab.REQUIRED_MANIFEST_FIELDS}
                m.update(condition=label, route_id="street-heavy", tier="tierA", display="1x1@60", started_at=f"2026-12-22T18:05:{i:02d}Z", build_hash="a"*7 if label=="A" else "b"*7,
                         binary_sha256=("a" if label=="A" else "b")*64,env={"_none_set":True},settings={"presets":"native"},
                         cache=dict.fromkeys(("shader","dstore","os_file","in_session"),"warm"),
                         capture=["title","gpu"], segments=["gameplay"], fps_cap=30, intervals_sha256=ab.sha256_file(p),
                         iq_report_sha256=sorted(ab.sha256_file(r) for r in receipts))
                mp=root/f"{i}.json";mp.write_text(json.dumps(m));ms.append((mp,m));manifests+=["--manifest",mp]
            short=baseargs+["--bootstrap-reps","30"]; both=["--iq-report",receipts[0],"--iq-report",receipts[1]]
            for args in [[],["--screening-ok"],["--iq","PASS"],manifests,manifests+both[:-2],both,manifests[:-2]+both]:
                code,out=run(summarise.main,short+args);self.assertEqual(code,2,out)
            args=short+manifests+both
            code,out=run(summarise.main,args+["--bootstrap-reps","1"])
            self.assertEqual(code,2,out); self.assertIn("at least 1000 resamples", out)
            code,out=run(summarise.main,args+["--bootstrap-reps","1000"])
            self.assertEqual(code,0,out);self.assertIn("VERDICT: PASS",out)
            for updates in ({"tier":"tierB"}, {"display":"1920x1080@60"}):
                for path,original in ms:
                    path.write_text(json.dumps({**original, **updates}))
                code,out=run(summarise.main,args)
                self.assertEqual(code,2,out); self.assertIn("route, tier and full output size",out)
            for path,original in ms:
                path.write_text(json.dumps(original))
            mp,m=ms[3]
            for key,val in (("settings",{"preset":"lower"}),("route_id","interior"),("condition","B"),("iq_report_sha256",[]),("intervals_sha256","f"*64)):
                mp.write_text(json.dumps({**m,key:val})); code,out=run(summarise.main,args)
                self.assertEqual(code,2,out)
            mp.write_text(json.dumps(m))
            p=files[3]; p.write_text(p.read_text().replace(",100,0,0,0,5000",",100,0,,0,5000",1))
            mp.write_text(json.dumps({**m,"intervals_sha256":ab.sha256_file(p)}))
            code,out=run(summarise.main,args); self.assertEqual(code,2,out); self.assertIn("dropped_indirect",out)


if __name__ == "__main__":
    unittest.main()
