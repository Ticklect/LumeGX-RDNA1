use super::*;

#[test]
fn a_texture_the_card_writes_or_not_in_the_common_layout_stays_on_the_graphics_queue() {
    assert_eq!(choose(true, 0, false, false), Ok(()));
    assert_eq!(choose(true, 0x4, false, false), Err(Refused::Written));
    assert_eq!(choose(true, 0x1, false, false), Err(Refused::Written));
    assert_eq!(choose(false, 0, false, false), Err(Refused::Layout));
    assert_eq!(choose(true, 0, true, false), Err(Refused::Named));
    assert_eq!(choose(true, 0, false, true), Err(Refused::Pending));
    // (Resource flags that do not let the card write it: simultaneous access, cross adapter.)
    assert_eq!(choose(true, 0x20 | 0x10, false, false), Ok(()));
}

#[test]
fn the_ledger_says_an_upload_is_pending_until_its_submission_finished() {
    let mut l = Ledger::default();
    l.note(7, Went::Graphics, 10);
    assert!(l.pending(7, Went::Graphics, 9));
    assert!(!l.pending(7, Went::Copy, 9));
    assert!(!l.pending(7, Went::Graphics, 10));
    l.note(7, Went::Copy, 11);
    assert!(!l.pending(7, Went::Graphics, 9));
    assert!(l.pending(7, Went::Copy, 10));
    l.prune(11);
    assert!(!l.pending(7, Went::Copy, 0));
}

#[test]
fn an_older_copy_of_the_same_shape_is_left_out_and_no_call_writes_a_subresource_twice() {
    let s = [64, 64, 1];
    let t = [32, 32, 1];
    // Texture 1 sub 0 three times (the last two in the same shape), texture 2 once.
    let copies = [(1, 0, s), (2, 0, s), (1, 0, t), (1, 0, t), (1, 1, s)];
    // (1,0,s) is kept: no later copy writes it in that shape. (1,0,t) at 2 is left out.
    assert_eq!(runs(&copies), vec![vec![0, 1], vec![3, 4]]);
    assert!(runs(&[]).is_empty());
    assert_eq!(runs(&[(1, 0, s), (1, 0, s)]), vec![vec![1]]);
}

// A model of the host's three queues (graphics, compute, copy) with their fences, running the
// object uploads of a submission as `Host::object_send` and the submission's call as
// `Host::submit` (the sends' signal, the compute lists' floor, `behind_copies` before every
// call), and a card that runs the queues in any order their waits allow.

const G: usize = 0;
const C: usize = 1;
const K: usize = 2;

#[derive(Clone, Copy, Debug)]
enum Op {
    Wait { fence: usize, value: u64 },
    Signal { fence: usize, value: u64, ends: Option<u64> },
    Upload { tex: usize, n: u64 },
    Read { tex: usize, n: u64 },
}

/// Textures: whether in the common layout, their flags.
const TEXTURES: [(bool, u32); 4] = [(true, 0), (true, 0), (false, 0), (true, 0x4)];

struct Model {
    copy_form: bool,
    ops: [Vec<Op>; 3],
    sent: [u64; 3],
    unsignalled: bool,
    waited_copy: [u64; 2],
    waited_other: [u64; 2],
    sends_at: u64,
    ledger: Ledger,
    /// Waits put on a host queue for the other on the uploads' account.
    upload_waits: u64,
    /// Waits put on the copy queue.
    copy_queue_waits: u64,
}

impl Model {
    fn new(copy_form: bool) -> Model {
        Model {
            copy_form,
            ops: Default::default(),
            sent: [0; 3],
            unsignalled: false,
            waited_copy: [0; 2],
            waited_other: [0; 2],
            sends_at: 0,
            ledger: Ledger::default(),
            upload_waits: 0,
            copy_queue_waits: 0,
        }
    }

    fn signal(&mut self, q: usize, ends: Option<u64>) -> u64 {
        self.sent[q] += 1;
        let value = self.sent[q];
        self.ops[q].push(Op::Signal { fence: q, value, ends });
        value
    }

    fn behind_copies(&mut self, q: usize) {
        if std::mem::take(&mut self.unsignalled) {
            self.signal(K, None);
        }
        if self.sent[K] > self.waited_copy[q] {
            self.waited_copy[q] = self.sent[K];
            self.ops[q].push(Op::Wait { fence: K, value: self.sent[K] });
        }
    }

    fn order(&mut self, q: usize, value: u64) -> bool {
        if value <= self.waited_other[q] {
            return false;
        }
        self.waited_other[q] = value;
        self.ops[q].push(Op::Wait { fence: 1 - q, value });
        true
    }

    /// Submission `n` on host queue `queue`: `uploads` (textures) ahead of it, its lists'
    /// `reads`; `finished`, the newest submission the CPU knows finished.
    fn submit(&mut self, n: u64, queue: usize, uploads: &[usize], reads: &[usize], finished: u64) {
        self.ledger.prune(finished);
        let mut sends_made = false;
        let mut copies = Vec::new();
        for &tex in uploads {
            let (common, flags) = TEXTURES[tex];
            let pending = self.ledger.pending(tex, Went::Graphics, finished);
            if self.copy_form && choose(common, flags, false, pending).is_ok() {
                copies.push((tex, 0, [1, 1, 1]));
                self.ledger.note(tex, Went::Copy, n);
                continue;
            }
            if self.ledger.pending(tex, Went::Copy, finished) {
                self.behind_copies(G);
            }
            // (`graphics_send`: behind every compute flight; the model's flights name nothing.)
            sends_made = true;
            if self.sent[C] > 0 && self.order(G, self.sent[C]) {
                self.upload_waits += 1;
            }
            self.ops[G].push(Op::Upload { tex, n });
            self.ledger.note(tex, Went::Graphics, n);
        }
        for run in runs(&copies) {
            for i in run {
                self.ops[K].push(Op::Upload { tex: copies[i].0, n });
            }
            self.unsignalled = true;
        }
        if sends_made {
            self.sends_at = self.signal(G, None);
        }
        if queue == C && self.sends_at > 0 && self.order(C, self.sends_at) {
            self.upload_waits += 1;
        }
        self.behind_copies(queue);
        for &tex in reads {
            self.ops[queue].push(Op::Read { tex, n });
        }
        self.signal(queue, Some(n));
        self.copy_queue_waits = self.ops[K].iter().filter(|o| matches!(o, Op::Wait { .. })).count() as u64;
    }
}

/// The card: runs the queues' ops in an order its seed picks among those their waits allow;
/// each upload and read has a start and an end, the queue's next op starting after its end.
struct Card {
    pc: [usize; 3],
    running: [Option<(Op, u64)>; 3],
    fences: [u64; 3],
    clock: u64,
    /// Per (op kind, texture, submission): start and end.
    spans: Vec<(bool, usize, u64, u64, u64)>,
    done: HashSet<u64>,
    seed: u64,
}

impl Card {
    fn new(seed: u64) -> Card {
        Card { pc: [0; 3], running: [None; 3], fences: [0; 3], clock: 0, spans: Vec::new(), done: HashSet::new(), seed }
    }

    fn next(&mut self) -> u64 {
        self.seed = self.seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.seed >> 33
    }

    /// One step: false if nothing can move.
    fn step(&mut self, ops: &[Vec<Op>; 3]) -> bool {
        let mut can = Vec::new();
        for q in 0..3 {
            if self.running[q].is_some() {
                can.push(q);
            } else if let Some(op) = ops[q].get(self.pc[q]) {
                match *op {
                    Op::Wait { fence, value } if self.fences[fence] < value => {}
                    _ => can.push(q),
                }
            }
        }
        if can.is_empty() {
            return false;
        }
        let q = can[(self.next() as usize) % can.len()];
        self.clock += 1;
        if let Some((op, start)) = self.running[q].take() {
            match op {
                Op::Upload { tex, n } => self.spans.push((true, tex, n, start, self.clock)),
                Op::Read { tex, n } => self.spans.push((false, tex, n, start, self.clock)),
                _ => unreachable!(),
            }
            return true;
        }
        let op = ops[q][self.pc[q]];
        self.pc[q] += 1;
        match op {
            Op::Wait { .. } => {}
            Op::Signal { fence, value, ends } => {
                self.fences[fence] = value;
                if let Some(n) = ends {
                    self.done.insert(n);
                }
            }
            Op::Upload { .. } | Op::Read { .. } => self.running[q] = Some((op, self.clock)),
        }
        true
    }

    /// The newest submission with every one up to it done.
    fn finished(&self) -> u64 {
        let mut n = 0;
        while self.done.contains(&(n + 1)) {
            n += 1;
        }
        n
    }
}

/// Runs `submissions` random submissions in one form, with the card moving between them, and
/// returns the model and the card drained.
fn play(copy_form: bool, seed: u64, submissions: u64) -> (Model, Card) {
    let mut m = Model::new(copy_form);
    let mut card = Card::new(seed);
    let mut rng = seed ^ 0x9e37_79b9_7f4a_7c15;
    let mut next = move || {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        rng >> 33
    };
    // The submissions whose lists read each texture.
    let mut readers: Vec<Vec<u64>> = vec![Vec::new(); TEXTURES.len()];
    for n in 1..=submissions {
        for _ in 0..(next() % 6) {
            card.step(&m.ops);
        }
        let finished = card.finished();
        let queue = if next() % 3 == 0 { C } else { G };
        // The title's rule: it fills a texture's memory only once the lists that read it
        // before have finished.
        let uploads: Vec<usize> = (0..TEXTURES.len())
            .filter(|&t| next() % 2 == 0 && readers[t].iter().all(|&r| r <= finished))
            .collect();
        let reads: Vec<usize> = (0..TEXTURES.len()).filter(|_| next() % 2 == 0).collect();
        for &t in &reads {
            readers[t].push(n);
        }
        m.submit(n, queue, &uploads, &reads, finished);
    }
    while card.step(&m.ops) {}
    (m, card)
}

#[test]
fn every_upload_lands_before_the_lists_of_its_submission_and_after_older_uploads_of_its_texture() {
    for copy_form in [false, true] {
        for seed in 1..400u64 {
            let (m, card) = play(copy_form, seed, 40);
            // Drained: no wait was left standing.
            for q in 0..3 {
                assert_eq!(card.pc[q], m.ops[q].len(), "seed {seed}: queue {q} stuck");
            }
            let uploads: Vec<_> = card.spans.iter().filter(|s| s.0).collect();
            let reads: Vec<_> = card.spans.iter().filter(|s| !s.0).collect();
            for r in &reads {
                for u in uploads.iter().filter(|u| u.1 == r.1 && u.2 <= r.2) {
                    assert!(u.4 < r.3, "seed {seed} copy form {copy_form}: read {r:?} began before upload {u:?} ended");
                }
            }
            for a in &uploads {
                for b in uploads.iter().filter(|b| b.1 == a.1 && b.2 > a.2) {
                    assert!(a.4 < b.3, "seed {seed} copy form {copy_form}: upload {b:?} began before {a:?} ended");
                }
            }
        }
    }
}

#[test]
fn the_copy_form_puts_no_wait_on_any_queue_for_uploads_it_takes() {
    let mut waits = [0u64; 2];
    for (i, copy_form) in [false, true].into_iter().enumerate() {
        for seed in 1..200u64 {
            let mut m = Model::new(copy_form);
            // Compute work in the air, then uploads only of textures the copy queue takes, read
            // by both queues' later lists.
            m.submit(1, C, &[], &[1], 0);
            m.submit(2, G, &[0, 1], &[0], 0);
            m.submit(3, C, &[0], &[0, 1], 0);
            m.submit(4, G, &[1], &[1], 0);
            assert_eq!(m.copy_queue_waits, 0);
            waits[i] += m.upload_waits;
            let mut card = Card::new(seed);
            while card.step(&m.ops) {}
            for q in 0..3 {
                assert_eq!(card.pc[q], m.ops[q].len());
            }
        }
    }
    assert!(waits[0] > 0, "the graphics form waits for the compute flights");
    assert_eq!(waits[1], 0, "the copy form waits for neither host queue");
}

#[test]
fn a_texture_the_copy_queue_cannot_take_keeps_todays_waits() {
    let mut m = Model::new(true);
    m.submit(1, C, &[], &[2], 0);
    // Texture 2 is not in the common layout, texture 3 the card may write.
    m.submit(2, G, &[2, 3], &[2, 3], 0);
    assert!(m.ops[K].is_empty());
    assert_eq!(m.upload_waits, 1);
}

#[test]
fn a_texture_switching_queues_is_ordered_both_ways() {
    let mut m = Model::new(true);
    // An upload on the copy queue ahead of a compute submission: the graphics queue is not
    // behind it yet.
    m.submit(1, C, &[0], &[0], 0);
    let before = m.ops[G].len();
    // Texture 2 stands for texture 0 after a barrier of the title's left it in another
    // layout: its next upload goes on the graphics queue, behind the copy queue first.
    m.ledger.note(2, Went::Copy, 1);
    m.submit(2, C, &[2], &[], 0);
    // The graphics upload went behind the copy queue, before it.
    let wait = m.ops[G][before..].iter().position(|o| matches!(o, Op::Wait { fence: K, .. }));
    let upload = m.ops[G][before..].iter().position(|o| matches!(o, Op::Upload { tex: 2, .. }));
    assert!(wait.is_some() && wait < upload);
    // And back: a graphics upload not finished keeps the next one off the copy queue.
    m.submit(3, G, &[0], &[], 0);
    let copies = m.ops[K].iter().filter(|o| matches!(o, Op::Upload { tex: 0, .. })).count();
    m.ledger.note(0, Went::Graphics, 3);
    m.submit(4, G, &[0], &[], 2);
    assert_eq!(m.ops[K].iter().filter(|o| matches!(o, Op::Upload { tex: 0, .. })).count(), copies);
    m.submit(5, G, &[0], &[], 4);
    assert_eq!(m.ops[K].iter().filter(|o| matches!(o, Op::Upload { tex: 0, .. })).count(), copies + 1);
}
