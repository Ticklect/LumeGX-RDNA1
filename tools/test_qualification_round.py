"""Counterexamples from the native 1.0.11 measurement audit; no game/GPU."""
import contextlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest

import log_report as report
sys.path.insert(0, str(Path(__file__).resolve().parent / "ab_automation"))
import ab_common as ab


class Qualification(unittest.TestCase):
    def test_native_raw_clock_cli_and_5s_hitch(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            p = root / "block.csv"
            p.write_text(",".join(report.NATIVE_DIAG) + "\n" +
                         "0,100,0,0,0,0,0,0,0\n"
                         "1,16767,16667,20,0,0,1,0,0\n"
                         "2,7016767,7000000,20,0,0,3,0,0\n")
            log = root / "play.log"
            def cli(args):
                with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()) as out:
                    rc = report.main(["--json", *map(str, args)])
                    return rc, out.getvalue()
            for name, sample in [("other.csv",1),("block.csv",2)]:
                log.write_text(f'diag: per-frame CSV on (LARP_DIAG_CSV) path="{name}" sample={sample}\n')
                self.assertNotEqual(cli([log,p])[0],0)
            self.assertNotEqual(cli([p])[0],0)
            log.write_text('diag: per-frame CSV on (LARP_DIAG_CSV) path="C:\\test\\block.csv" sample=1\n')
            rc, output = cli([p,log])
            self.assertEqual(rc,0,output)
            data = json.loads(output)["title_exact"]
            self.assertEqual((data["n"],data["longest_ms"]), (2,7000))
            self.assertAlmostEqual(data["mean_fps"], 2000/(7000+16.667))
            self.assertNotEqual(cli([p,log,"--frames",p])[0],0)
            log.write_text(log.read_text()*2)
            self.assertNotEqual(cli([p,log])[0],0)

    def test_ambiguous_shown_cannot_establish_title(self):
        for schema in ("ms","interval_ms","present_interval_ms","shown_interval_ms",
                       "frame_ms","frametime_ms","frame_time_ms"):
            self.assertEqual(report.parse_frames(schema+"\n8\n"),[])
        for t in ("nan","inf","", "-1","0"):
            with self.assertRaises(ValueError):
                report.parse_frames(f"title_frame_ms,tag\n10,ok\n{t},bad\n")

    def test_legacy_audio_alias_cannot_hide_regression(self):
        def block(label, names, values):
            return ab.parse_block_text(f"segment,title_frame_ms,{names}\ngameplay,33,{values}\n",label,"block")
        va, vb = block("A","audio_dry","0"), block("B","audio_dry_blocks","4")
        verdict, *_ = ab.judge([va,vb,vb,va],bootstrap_reps=1)
        self.assertTrue(any("audio dry" in msg for msg in verdict.hard_fails))
        self.assertEqual(block("B","audio_dry,audio_dry_blocks","4,4").covariates,{"audio_dry":4})
        with self.assertRaisesRegex(ValueError,"contradictory"):
            block("B","audio_dry,audio_dry_blocks","0,4")


if __name__ == "__main__":
    unittest.main()
