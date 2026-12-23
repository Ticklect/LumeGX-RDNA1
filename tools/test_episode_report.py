import io
import random
import unittest
from datetime import datetime, timedelta

import episode_report as er


class Episodes(unittest.TestCase):
    def test_overlapping_threads_are_not_additive(self):
        a=er.Union([(2,8),(4,9),(10,11),(9,10),(3,5)])
        self.assertEqual(a.before(12)-a.before(0),9)
        self.assertEqual(a.before(7)-a.before(5),2)
        r=random.Random(444)
        for _ in range(100):
            spans=[sorted(r.sample(range(45),2)) for i in range(15)]
            u=er.Union(spans)
            oracle={t for a,b in spans for t in range(a,b)}
            for t in range(50):
                self.assertEqual(u.before(t),sum(time<t for time in oracle))

    def test_timeline_crossing_different_tag_and_unreported_gap(self):
        header='kind,tag,tid,t0_ns,t1_ns,arg,extra\n'
        events='1,2,1,10000000,11000000,0,0\n1,1,1,0,1000000,0,0\n'
        # 4 ms + 8 ms under two overlap clocks, nine wall milliseconds, not twelve.
        events+='5,0,2,1000000,9000000,0,0\n5,2,3,6000000,12000000,0,0\n'
        events+='1,4,1,50000000,50100000,0,0\n'
        out=er.timeline_summary(io.StringIO(header+events))
        self.assertEqual(out['complete_intervals'],1)
        self.assertEqual(out['missing_tag_ranges_excluded'],1)
        self.assertEqual(out['longest_intervals'][0]['cpu_wall_coverage_ms']['landing_wait'],9)
        with self.assertRaises(ValueError):
            er.timeline_summary(io.StringIO(header+events+events))
        with self.assertRaises(ValueError):
            er.timeline_summary(io.StringIO(header+events+'5,2,1,4,2,0,0\n'))

    @staticmethod
    def rows(tokens,intervals,gauge=0):
        rows=[','.join(er.TITLE)]
        now=0
        for token,us in zip(tokens,intervals):
            now+=us
            rows.append(f'{token},{now},{us},112,0,0,0,{gauge},1')
        return io.StringIO('\n'.join(rows))

    def test_return_clock_not_token_and_no_fg_or_queue_inference(self):
        rows,jumps=er.title_rows(self.rows([12,12,14,15,16,17],[0,33333,33334,50000,60000,7000000],7),
                                 [('ab.csv',1)],'AB.csv')
        result=er.title_summary(rows)
        self.assertEqual((jumps,result['n'],result['over50']),(2,5,2))
        self.assertEqual(result['top_episodes_by_excess'][0]['n'],3)
        self.assertEqual(result['max_ms'],7000)
        self.assertEqual(result['slow1_k'],1)
        self.assertFalse(result['p99_minimum_3000_met'])
        self.assertAlmostEqual(result['mean_fps'],5000000/(33333+33334+50000+60000+7000000))
        self.assertEqual(result['status'],'screening_only')

    def test_rejects_non_native_or_unmatched_inputs(self):
        for banners in [[],[('x.csv',1)],[('a.csv',2)],[('a.csv',1)]*2]:
            with self.assertRaises(ValueError):
                er.title_rows(self.rows([0,1],[0,20000]),banners,'A.csv')
        H=','.join(er.TITLE)+'\n'
        for bad in ['title_frame_ms\n30\n',H+'0,0,0,0\n',H+'0,0,0,0,0,0,0,0,0\n1,20,nan,1,0,0,0,0,0',
                    H+'0,0,1,0,0,0,0,0,0',H+'0,1,0,0,0,0,0,0,0\n1,3,4294967295,0,0,0,0,0,0',
                    H+'0,1,0,0,0,0,0,0,0\n1,1,11,0,0,0,0,0,0']:
            with self.assertRaises(ValueError):
                er.title_rows(io.StringIO(bad),[('a.csv',1)],'a.csv')

    def test_aggregate_uses_counts_not_mean_percent_and_rejects_stale_pair(self):
        t=datetime(2026,12,22,16,0)
        def window(n, dt, hitches, offset=0):
            return {'at':t,'present':{'frames':n,'at':t-timedelta(seconds=offset),
                                      'over_50':hitches,'longest':70},
                    'draws':6000,'ms':dt,'fps':1000/dt}
        d={'windows':[window(100,40,2),window(10,80,4),window(900,999,900,1)],'card':[], 'waits':[]}
        r=er.logged_summary(d)
        self.assertEqual((r['all']['paired_windows'],r['all']['window_count'],r['all']['hitches_over50']),(2,3,6))
        self.assertAlmostEqual(r['all']['approx_fps_from_rounded_window_ms'],110000/4800)
        self.assertEqual(r['all']['observed_intervals'],110)
        self.assertIsNone(r['reported_thread_wait_ms_sum'])


if __name__=='__main__':
    unittest.main()
