//! Isolates where query time goes: dictionary lookup vs scoring vs our collector/columns.
use jld_core::query::parse_query;
use jld_engine::{PayloadMode, Registry, SearchRequest};
use std::time::Instant;
use tantivy::collector::{Count, TopDocs};
use tantivy::query::TermQuery;
use tantivy::schema::IndexRecordOption;

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let name = args.get(1).map(|s| s.as_str()).unwrap_or("bench");
    let coll = Registry::new().unwrap().open(name).unwrap();
    let snap = coll.snapshot().unwrap();
    let searcher = snap.searcher();
    let fields = snap.fields();
    const RUNS: usize = 300;
    fn bench(label: &str, mut f: impl FnMut()) {
        for _ in 0..30 {
            f();
        }
        let mut s = Vec::new();
        for _ in 0..RUNS {
            let t = Instant::now();
            f();
            s.push(t.elapsed().as_secs_f64() * 1e3);
        }
        println!(
            "{:<58} p50={:7.3} ms  p95={:7.3} ms",
            label,
            pct(&mut s, 0.5),
            pct(&mut s, 0.95)
        );
    }
    let needle = parse_query("zzthousandth").unwrap();
    let term = tantivy::Term::from_field_text(fields.text[0].field, "zzthousandth");
    let needle1 = parse_query("zzhundredth").unwrap();
    let term1 = tantivy::Term::from_field_text(fields.text[0].field, "zzhundredth");
    let tq1 = TermQuery::new(term1.clone(), IndexRecordOption::WithFreqs);
    let rare = parse_query("zzrare").unwrap();
    let tq = TermQuery::new(term.clone(), IndexRecordOption::WithFreqs);
    bench(
        "Count collector on 0.1% term (pure tantivy, no scoring)",
        || {
            std::hint::black_box(searcher.search(&tq, &Count).unwrap());
        },
    );
    bench(
        "TopDocs::order_by_score K=10 (tantivy collector, scoring)",
        || {
            std::hint::black_box(
                searcher
                    .search(&tq, &TopDocs::with_limit(10).order_by_score())
                    .unwrap(),
            );
        },
    );
    bench("jld TopKCollector ids-only K=10", || {
        std::hint::black_box(
            snap.search(
                &SearchRequest {
                    after: None,
                    query: Some(&needle),
                    filters: &[],
                    k: 10,
                    payload: PayloadMode::None,
                },
                None,
            )
            .unwrap(),
        );
    });
    bench("jld count via search k=1 (plan+collect)", || {
        std::hint::black_box(
            snap.search(
                &SearchRequest {
                    after: None,
                    query: Some(&needle),
                    filters: &[],
                    k: 1,
                    payload: PayloadMode::None,
                },
                None,
            )
            .unwrap(),
        );
    });
    // Dictionary-only lookups
    let trace = format!("tr-{:0>12}", "abc");
    let kterm = tantivy::Term::from_field_text(fields.keyword[1].0, &trace);
    bench("doc_freq lookup of a trace term across segments", || {
        std::hint::black_box(searcher.doc_freq(&kterm).unwrap());
    });
    // Column opening cost per segment
    bench("open __fg + __off columns for all segments", || {
        for sr in searcher.segment_readers() {
            let ff = sr.fast_fields();
            std::hint::black_box(ff.u64("__fg").unwrap().first(0));
            std::hint::black_box(ff.u64("__off").unwrap().first(0));
        }
    });
    // Column reads for 10k docs in one segment
    let (sr, col) = {
        let mut best = None;
        for sr in searcher.segment_readers() {
            let c = sr.fast_fields().u64("__fg").unwrap();
            if best.is_none() {
                best = Some((sr, c));
            }
        }
        best.unwrap()
    };
    bench("100k sequential first() reads on one __fg column", || {
        let mut acc = 0u64;
        for d in 0..100_000u32 {
            acc += col.first(d).unwrap_or(0);
        }
        std::hint::black_box(acc);
    });
    bench("100k strided(37) first() reads on one __fg column", || {
        let mut acc = 0u64;
        for k in 0..100_000u32 {
            let d = (k as usize * 37 + 11) % (sr.max_doc() as usize - 1);
            acc += col.first(d as u32).unwrap_or(0);
        }
        std::hint::black_box(acc);
    });
    bench("100k values().get_val strided(37) reads", || {
        let vals = &col.values;
        let mut acc = 0u64;
        for k in 0..100_000u32 {
            let d = (k as usize * 37 + 11) % (sr.max_doc() as usize - 1);
            acc += vals.get_val(d as u32);
        }
        std::hint::black_box(acc);
    });
    println!("segments: {}", searcher.segment_readers().len());
    println!(
        "num_docs={} field id of t:/message in map = {:?} in index schema = {:?} doc_freq(needle_thousandth)={}",
        searcher.num_docs(),
        fields.text[0].field,
        searcher.schema().get_field("t:/message"),
        searcher.doc_freq(&term).unwrap()
    );
    let _ = sr;
    // How many docs actually match?
    let n = searcher.search(&tq, &Count).unwrap();
    println!("matches for needle_thousandth: {n}");
    // Iterate postings without scoring and with scoring, manually.
    use tantivy::query::{EnableScoring, Query};
    bench("manual iterate postings, no scoring", || {
        let w = tq
            .weight(EnableScoring::disabled_from_searcher(&searcher))
            .unwrap();
        let mut n = 0u32;
        for sr in searcher.segment_readers() {
            let mut sc = w.scorer(sr, 1.0).unwrap();
            while sc.advance() != tantivy::TERMINATED {
                n += 1;
            }
        }
        std::hint::black_box(n);
    });
    bench("manual iterate postings, BM25 scoring", || {
        let w = tq
            .weight(EnableScoring::enabled_from_searcher(&searcher))
            .unwrap();
        let mut acc = 0f32;
        for sr in searcher.segment_readers() {
            let mut sc = w.scorer(sr, 1.0).unwrap();
            while sc.advance() != tantivy::TERMINATED {
                acc += sc.score();
            }
        }
        std::hint::black_box(acc);
    });
    bench("TopDocs K=10 on 1% term (100k docs)", || {
        std::hint::black_box(
            searcher
                .search(&tq1, &TopDocs::with_limit(10).order_by_score())
                .unwrap(),
        );
    });
    bench("jld TopKCollector 1% term ids-only K=10", || {
        std::hint::black_box(
            snap.search(
                &SearchRequest {
                    after: None,
                    query: Some(&needle1),
                    filters: &[],
                    k: 10,
                    payload: PayloadMode::None,
                },
                None,
            )
            .unwrap(),
        );
    });
    bench("jld TopKCollector rare term (10 docs) K=10", || {
        std::hint::black_box(
            snap.search(
                &SearchRequest {
                    after: None,
                    query: Some(&rare),
                    filters: &[],
                    k: 10,
                    payload: PayloadMode::None,
                },
                None,
            )
            .unwrap(),
        );
    });
    bench("TopDocs K=10 on rare term", || {
        std::hint::black_box(
            searcher
                .search(
                    &TermQuery::new(
                        tantivy::Term::from_field_text(fields.text[0].field, "zzrare"),
                        IndexRecordOption::WithFreqs,
                    ),
                    &TopDocs::with_limit(10).order_by_score(),
                )
                .unwrap(),
        );
    });
    // Parametrised variants: 0 = open cols only, 1 = read fg via first(), 2 = read fg+off via first(), 3 = fg+off via values.get_val
    struct Var {
        k: usize,
        mode: u8,
    }
    struct VarSeg {
        heap: std::collections::BinaryHeap<(u32, u32)>,
        k: usize,
        mode: u8,
        fg: tantivy::columnar::Column<u64>,
        off: tantivy::columnar::Column<u64>,
    }
    impl Collector for Var {
        type Fruit = Vec<(u32, u32)>;
        type Child = VarSeg;
        fn for_segment(
            &self,
            _: tantivy::SegmentOrdinal,
            seg: &tantivy::SegmentReader,
        ) -> tantivy::Result<Self::Child> {
            let ff = seg.fast_fields();
            Ok(VarSeg {
                heap: std::collections::BinaryHeap::new(),
                k: self.k,
                mode: self.mode,
                fg: ff.u64("__fg")?,
                off: ff.u64("__off")?,
            })
        }
        fn requires_scoring(&self) -> bool {
            true
        }
        fn merge_fruits(&self, fruits: Vec<Vec<(u32, u32)>>) -> tantivy::Result<Self::Fruit> {
            Ok(fruits.into_iter().flatten().collect())
        }
    }
    impl SegmentCollector for VarSeg {
        type Fruit = Vec<(u32, u32)>;
        #[inline(never)]
        fn collect(&mut self, doc: tantivy::DocId, s: tantivy::Score) {
            let key = match self.mode {
                0 => (s.to_bits(), doc),
                1 => {
                    let v = self.fg.first(doc).unwrap_or(0);
                    (s.to_bits() ^ v as u32, doc)
                }
                2 => {
                    let a = self.fg.first(doc).unwrap_or(0);
                    let b = self.off.first(doc).unwrap_or(0);
                    (s.to_bits() ^ (a as u32) ^ (b as u32), doc)
                }
                _ => {
                    let a = self.fg.values.get_val(doc);
                    let b = self.off.values.get_val(doc);
                    (s.to_bits() ^ (a as u32) ^ (b as u32), doc)
                }
            };
            if self.heap.len() < self.k {
                self.heap.push(key);
            } else if let Some(w) = self.heap.peek()
                && key < *w
            {
                self.heap.pop();
                self.heap.push(key);
            }
        }
        fn harvest(self) -> Vec<(u32, u32)> {
            self.heap.into_iter().collect()
        }
    }
    for (mode, name) in [
        (0u8, "open cols only"),
        (1, "read fg first()"),
        (2, "read fg+off first()"),
        (3, "read fg+off get_val"),
    ]
    .into_iter()
    .map(|(m, n)| (m, n.to_string()))
    .collect::<Vec<_>>()
    {
        bench(&format!("variant [{name}] 0.1% term K=10"), || {
            std::hint::black_box(searcher.search(&tq, &Var { k: 10, mode }).unwrap());
        });
    }
    // Column-free variant of the jld collector: same heap discipline, keyed on (score, doc).
    struct NoCol {
        k: usize,
    }
    struct NoColSeg {
        heap: std::collections::BinaryHeap<(u32, u32)>,
        k: usize,
    }
    impl Collector for NoCol {
        type Fruit = Vec<(u32, u32)>;
        type Child = NoColSeg;
        fn for_segment(
            &self,
            _: tantivy::SegmentOrdinal,
            _: &tantivy::SegmentReader,
        ) -> tantivy::Result<Self::Child> {
            Ok(NoColSeg {
                heap: std::collections::BinaryHeap::new(),
                k: self.k,
            })
        }
        fn requires_scoring(&self) -> bool {
            true
        }
        fn merge_fruits(&self, fruits: Vec<Vec<(u32, u32)>>) -> tantivy::Result<Self::Fruit> {
            Ok(fruits.into_iter().flatten().collect())
        }
    }
    impl SegmentCollector for NoColSeg {
        type Fruit = Vec<(u32, u32)>;
        fn collect(&mut self, doc: tantivy::DocId, s: tantivy::Score) {
            let key = (
                s.to_bits() ^ (((s.to_bits() >> 31) as i32) >> 1) as u32,
                doc,
            );
            if self.heap.len() < self.k {
                self.heap.push(key);
            } else if let Some(w) = self.heap.peek()
                && key < *w
            {
                self.heap.pop();
                self.heap.push(key);
            }
        }
        fn harvest(self) -> Vec<(u32, u32)> {
            self.heap.into_iter().collect()
        }
    }
    bench("column-free jld-style collector, 0.1% term K=10", || {
        std::hint::black_box(searcher.search(&tq, &NoCol { k: 10 }).unwrap());
    });
    bench("column-free jld-style collector, 1% term K=10", || {
        std::hint::black_box(searcher.search(&tq1, &NoCol { k: 10 }).unwrap());
    });
    // Our collector but unscored (via filter-only-like path is impossible); instead time a
    // collector that only counts pushes.
    use tantivy::collector::{Collector, SegmentCollector};
    struct PushCount;
    struct PushCountSeg(u64);
    impl Collector for PushCount {
        type Fruit = u64;
        type Child = PushCountSeg;
        fn for_segment(
            &self,
            _: tantivy::SegmentOrdinal,
            _: &tantivy::SegmentReader,
        ) -> tantivy::Result<Self::Child> {
            Ok(PushCountSeg(0))
        }
        fn requires_scoring(&self) -> bool {
            true
        }
        fn merge_fruits(&self, fruits: Vec<u64>) -> tantivy::Result<u64> {
            Ok(fruits.into_iter().sum())
        }
    }
    impl SegmentCollector for PushCountSeg {
        type Fruit = u64;
        fn collect(&mut self, _: tantivy::DocId, s: tantivy::Score) {
            self.0 += s as u64;
        }
        fn harvest(self) -> u64 {
            self.0
        }
    }
    bench("scored collector that only counts pushes", || {
        std::hint::black_box(searcher.search(&tq, &PushCount).unwrap());
    });
    let _ = <dyn Query>::count;
}
