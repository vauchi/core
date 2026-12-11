// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

// The chain of moves and the chain exchange (vauchi/private#1098 SC-77,
// #1392 SC-85), as spec 24d197c states them (branch
// issue/1098-model-findings, on issue/1098 at 9506f19):
// Social Recovery D1, D6, D7, D8, D10, D11, D12; In-Person Exchange E12
// (checks, saving and the eight-row table); Keys and Cards A4b (a
// broadcast never replaces a held commitment). Proposed, not built: this
// models the text, not Core.
//
// Abstractions. A key is an int; commit(k) is an injective function of
// the key (the algorithm byte is fixed at 0x01). A move is "made by the
// holder of key k over (k, following)": it exists only if an honest phone
// made it or the attacker holds k. A payload under id needs id's secret
// or a replay with that era's device keys; the attacker gets both for
// every retired owner key, so the device keys are folded into the
// identity key. Shared keys are fresh ints drawn in exchange order, and
// stand for D12's stamps too: the model's clocks agree. Every Hover or QR
// save gives a new key and sends a sibling D12's item, which may arrive
// late, out of order or more than once. Not modelled: E8's question for
// non-chain exchanges, the registry's contents, ratchets, the owner's
// other devices and their re-link (E6), the syncing of blocks, removals
// and revocations between siblings, and guardian shares.
//
// Actors: the owner's root O (app password, moves from its wrapped next
// seed) and two empty installs S1, S2 that a paper sheet can bring up;
// contacts A and B, and A2, a sibling device of A; an attacker holding
// its own keys 3 and 4 and every retired owner key (a key retires when an
// owner install reveals the key it committed to), replaying any public
// message, naming any commitment, and meeting any phone in person.
//
// Bounds: keys up to MAX_KEY = 16 (the owner's installs and B together
// make at most five moves), a payload's chain at most CHAIN_MAX = 2 moves
// (the 29 moves of 4,096 bytes, scaled down; the sender sends its newest
// two), the attacker's chains at most two moves: its own, an honest
// segment replayed, or one honest move continued by one of its own.
//
// The readings the first version had to force are now in the text.
//
// Rules modelled and not taken (vauchi/private#1098). An item that carries
// the keys its plan retired made a sibling retire a key it still held a
// contact under, and siblings that met the owner at different keys still
// ended on different keys. A sibling that drops an item whose broadcast
// commits to a key it holds, and retires the item's id, retired a key it
// held a contact under as soon as a thief named such a commitment (seeds
// 7 and 3). The older key a sibling can hold instead is a stated limit:
// the limit_ traces on items out of order and on different keys.
//
// Checked (Quint 0.33.0 through ci/formal-verification.sh, as listed in
// identity_moves.checks.sh; 2026-12-11):
//   quint test --main=as_specified --match='^<group>_', one run for each
//     of row1 to row8, heal, bound, sibling, limit, attacker, removal and
//     plain, each of which must select a trace: the eight rows of E12,
//     both heals, the bound, D12's items in both orders and a replay, the
//     limits, what the thief can and cannot do, what a removal takes, and
//     a QR exchange with a blocked contact;
//     each trace that reaches its end checks text_invariants
//   quint run --backend=typescript --max-steps=40 --max-samples=20000 --seed=7
//     --main=as_specified --invariant=text_invariants   no violation found
//     --invariant=witness_*                             violated (reached)
//     --invariant=no_contact_follows_a_forged_move      violated (the
//       stated limit of a contact two or more moves behind, reached)
//   quint test --match='^sentinel_' in every instance: the instance's own
//   sentinel traces pass and every other fails (all fail in
//   as_specified), and the sampler violates the invariant named for the
//   instance (second_successor by its trace alone; see the checks file).
// Sampling is not a proof. `quint verify` does not run: Apalache 0.62.1
// refuses the ranges over chain lengths (a known issue), so an exhaustive
// check needs the chains rewritten over fixed domains.
module identity_moves {
  // Sentinels: each removes or bends one rule of the text.
  const SKIP_RETIRED_CHECK: bool
  const ACCEPT_SECOND_SUCCESSOR: bool
  const BROADCAST_REPLACES_COMMITMENT: bool
  const FINALIZE_WITHOUT_PEER_CONFIRM: bool
  const WRITE_PLAN_ON_REFUSAL: bool
  const ONE_MOVE_PER_EXCHANGE: bool
  const LAND_ON_RETIRED: bool
  const LAST_ARRIVAL_WINS: bool
  const ITEM_IGNORES_TOMBSTONE: bool

  pure val NONE = 0
  pure val TWO_SUCCESSORS = "two successors"
  pure val TWO_CONTACTS = "two contacts"
  pure val KEY_A = 1
  pure val KEY_B = 2
  pure val KEY_X = 3
  pure val KEY_X_NEXT = 4
  pure val KEY_O = 10
  pure val FIRST_FRESH = 12
  pure val MAX_KEY = 16
  pure val CHAIN_MAX = 2

  pure def commit(k: int): int = 100 + k

  pure val OWNER = Set("O", "S1", "S2")
  pure val PHONES = Set("O", "S1", "S2", "A", "A2", "B")
  pure val ATTACKER_OWN = Set(KEY_X, KEY_X_NEXT)
  pure val ALL_COMMITS = 1.to(MAX_KEY).map(k => commit(k))

  pure def sibling(n: str): str = if (n == "A") "A2" else if (n == "A2") "A" else ""

  type Move = { key: int, fol: int }
  type Entry = { commit: int, shared: int, blocked: bool }
  type Phone = {
    ident: int,
    nextK: int,
    pw: bool,
    chain: List[Move],
    store: int -> Entry,
    kept: int -> int,
    retired: Set[int],
    // The keys whose identity revocation the phone received (C).
    tombs: Set[int],
  }
  type Payload = { id: int, F: int, chain: List[Move] }
  type Item = { to: str, moves: List[Move], id: int, F: int, shared: int }
  // why is "" for a plain refusal and TWO_SUCCESSORS for D7 step 1's,
  // with wkey the key that has two successors. TWO_CONTACTS marks step 2's
  // refusal of two matching contacts for the siblings' ghost alone: the
  // text gives that refusal no reason of its own, and no property reads it
  // as one.
  type Plan = { ok: bool, w: Phone, moved: bool, applied: List[Move], held: bool, why: str, wkey: int }
  type Outcome = Both | FirstOnly | SecondOnly
  // The last exchange, for the properties that speak of one: kind is
  // "complete" (a chain exchange both phones finalized), "plain" (both
  // finalized, no chain), "partial" (a lost last frame or a failed save),
  // "refused" (row 8, or the attacker's payload refused, with a and b
  // both the receiver) or "none" (any other step). reason and rkey are a
  // refusal's reason and key, also for the attacker's exchanges.
  type Last = {
    kind: str,
    a: str,
    b: str,
    shared: int,
    preA: Phone,
    preB: Phone,
    behind: int,
    heldB: bool,
    oldKey: int,
    oldEntry: Entry,
    reason: str,
    rkey: int,
  }

  type State = {
    ph: str -> Phone,
    fresh: int,
    nextShared: int,
    sheets: Set[int],
    // Every (revealed key, its following key) an owner install made: a
    // relation, since two recoveries from one sheet give one key two.
    ownerNext: Set[(int, int)],
    ownerRetired: Set[int],
    honestMoves: Set[Move],
    ownerMoves: Set[Move],
    broadcasts: Set[(int, int)],
    items: Set[Item],
    keptEver: Set[(str, int, int)],
    pins: Set[(str, int, int)],
    acceptedRetired: bool,
    last: Last,
    // Ghosts for the siblings' property: the items delivered at least
    // once, whether a block, revocation or removal touched A or A2, which
    // Core syncs between siblings and this model does not, and whether a
    // sibling dropped an item for two successors or for two contacts that
    // match one revealed key (D12's limit).
    delivered: Set[Item],
    unsynced: bool,
    split: bool,
    // Whether a sibling's item made a contact under a key the sibling
    // holds a revocation's tombstone for.
    itemRevived: bool,
  }

  var s: State

  pure val NO_PHONE: Phone = {
    ident: NONE, nextK: NONE, pw: false, chain: List(), store: Map(), kept: Map(), retired: Set(), tombs: Set(),
  }
  pure val NO_ENTRY: Entry = { commit: NONE, shared: NONE, blocked: false }
  pure val NO_EX: Last = {
    kind: "none", a: "", b: "", shared: NONE, preA: NO_PHONE, preB: NO_PHONE,
    behind: -1, heldB: false, oldKey: NONE, oldEntry: NO_ENTRY, reason: "", rkey: NONE,
  }

  pure def phone(ident: int, nextK: int, pw: bool): Phone = { ...NO_PHONE, ident: ident, nextK: nextK, pw: pw }

  pure def held(st: State): Set[int] = ATTACKER_OWN.union(st.ownerRetired)
  pure def ownerKeys(st: State): Set[int] =
    st.ownerNext.map(x => x._1).union(st.ownerNext.map(x => x._2))

  // ── Payloads (E12) and the chain bound (D6) ──
  pure def sent(c: List[Move]): List[Move] =
    if (c.length() <= CHAIN_MAX) c else c.slice(c.length() - CHAIN_MAX, c.length())

  pure def payload(p: Phone): Payload = { id: p.ident, F: commit(p.nextK), chain: sent(p.chain) }

  // ── D7, phase one: the payload alone ──
  pure def phaseOne(pl: Payload, bounded: bool): bool = {
    val c = pl.chain
    val n = c.length()
    and {
      not(bounded) or n <= CHAIN_MAX,
      c.indices().forall(i => c.indices().forall(j => i == j or c[i].key != c[j].key)),
      c.indices().forall(i => if (i + 1 < n) c[i].fol == commit(c[i + 1].key) else true),
      n == 0 or (c[n - 1].key == pl.id and c[n - 1].fol == pl.F),
    }
  }

  pure def refused(r: Phone, partial: Phone): Plan = {
    ok: false, w: if (WRITE_PLAN_ON_REFUSAL) partial else r, moved: false, applied: List(), held: false,
    why: "", wkey: NONE,
  }

  // ── D7, phase two: one step j on the working copy ──
  pure def stepTwo(acc: Plan, mv: Move): Plan = {
    val w = acc.w
    val kj = mv.key
    val fj = mv.fol
    val keeps = w.kept.keys().contains(kj)
    val S = w.store.keys().filter(c => w.store.get(c).commit == commit(kj))
    if (not(acc.ok)) acc
    // Step 1: applied before, or a second successor for one next key.
    else if (keeps and w.kept.get(kj) == fj) acc
    // Step 1's refusal carries its own reason: phase one passed, so the
    // move shown is signed by k_j, and W keeps another one by k_j.
    else if (keeps and not(ACCEPT_SECOND_SUCCESSOR)) { ...acc, ok: false, why: TWO_SUCCESSORS, wkey: kj }
    else if (ONE_MOVE_PER_EXCHANGE and acc.moved) acc
    // Step 2.
    else if (S.size() == 0) acc
    else if (S.size() > 1) { ...acc, ok: false, why: TWO_CONTACTS }
    else {
      val p = S.fold(NONE, (a, c) => c)
      val pe = w.store.get(p)
      val hasQ = w.store.keys().contains(kj)
      // Step 3, with no landing on a key W retired, in this plan or before.
      if (p == kj or pe.blocked or (not(LAND_ON_RETIRED) and w.retired.contains(kj))) { ...acc, ok: false }
      // Step 4, Q under k_j: blocked, or holding another commitment, refuses.
      else if (hasQ and not(w.store.get(kj).commit == NONE or w.store.get(kj).commit == fj)) { ...acc, ok: false }
      else if (hasQ and w.store.get(kj).blocked) { ...acc, ok: false }
      else {
        // Steps 4 and 5: P moves to k_j, or folds into Q, which keeps its
        // shared key (C4); the contact under k_j takes f_j. Step 6: keep the
        // move, retire P's key.
        val rest = w.store.keys().exclude(Set(p, kj))
        val base = if (hasQ) w.store.get(kj) else pe
        val store2 = rest.mapBy(c => w.store.get(c)).put(kj, { ...base, commit: fj })
        {
          ok: true,
          moved: true,
          applied: acc.applied.append(mv),
          held: false,
          why: "",
          wkey: NONE,
          w: { ...w, store: store2, kept: w.kept.put(kj, fj), retired: w.retired.union(Set(p)) },
        }
      }
    }
  }

  // After the last j: id must not be retired in W, a contact under id must
  // hold F or no commitment, and a blocked contact under id fails (E12
  // check 7). A key retired before the plan is E12 check 5's (and D12's),
  // made in check and checkItem, so that each sentinel bends one rule;
  // here it is a key this plan retired. An item without a broadcast
  // (F = NONE, a QR save) compares no commitment.
  pure def afterPlan(r: Phone, p2: Plan, pl: Payload): Plan = {
    val w = p2.w
    val under = w.store.keys().contains(pl.id)
    if (not(p2.ok)) { ...refused(r, w), why: p2.why, wkey: p2.wkey }
    else if (not(LAND_ON_RETIRED) and w.retired.exclude(r.retired).contains(pl.id)) refused(r, w)
    else if (under and w.store.get(pl.id).blocked) refused(r, w)
    else if (under and pl.F != NONE and w.store.get(pl.id).commit != NONE and w.store.get(pl.id).commit != pl.F) refused(r, w)
    else { ...p2, held: under }
  }

  pure def start(r: Phone): Plan = { ok: true, w: r, moved: false, applied: List(), held: false, why: "", wkey: NONE }

  // E12 checks 5 and 7 (1 to 4 and 6 hold by construction here).
  pure def check(r: Phone, pl: Payload): Plan =
    if (pl.id == r.ident) refused(r, r)
    else if (not(SKIP_RETIRED_CHECK) and r.retired.contains(pl.id)) refused(r, r)
    else if (not(phaseOne(pl, true))) refused(r, r)
    else afterPlan(r, pl.chain.foldl(start(r), stepTwo), pl)

  // D12, checks 1 and 2: phase one over the payload's chain (no E12 check
  // 2 bound), not the sibling's own id, a retired one or one it holds a
  // revocation's tombstone for, then phase two over the moves the sibling
  // does not keep with the same following.
  pure def checkItem(d: Phone, it: Item): Plan = {
    val pl = { id: it.id, F: it.F, chain: it.moves }
    val rest = it.moves.select(m => not(d.kept.keys().contains(m.key) and d.kept.get(m.key) == m.fol))
    if (not(phaseOne(pl, false))) refused(d, d)
    else if (it.id == d.ident) refused(d, d)
    else if (not(SKIP_RETIRED_CHECK) and d.retired.contains(it.id)) refused(d, d)
    else if (not(ITEM_IGNORES_TOMBSTONE) and d.tombs.contains(it.id)) refused(d, d)
    else afterPlan(d, rest.foldl(start(d), stepTwo), pl)
  }

  // ── Writing a save (E12 Saving, step 3; D12's write) ──
  // A held contact that holds no commitment takes the broadcast's.
  pure def save(w: Phone, pl: Payload, t: int): Phone = {
    val e =
      if (w.store.keys().contains(pl.id)) {
        val o = w.store.get(pl.id)
        { ...o, commit: if (o.commit == NONE) pl.F else o.commit, shared: t }
      } else { commit: pl.F, shared: t, blocked: false }
    { ...w, store: w.store.put(pl.id, e) }
  }

  // D12's write on the sibling d. The shared key stands for the stamp too:
  // keys are drawn in exchange order, so the model's clocks agree. The
  // item's key wins only over a key held under id before the plan with an
  // earlier stamp; a contact the plan brought to id takes it in any case.
  pure def saveItem(d: Phone, w: Phone, pl: Payload, t: int): Phone =
    if (LAST_ARRIVAL_WINS or not(d.store.keys().contains(pl.id)) or t > d.store.get(pl.id).shared) save(w, pl, t)
    else {
      val o = w.store.get(pl.id)
      { ...w, store: w.store.put(pl.id, { ...o, commit: if (o.commit == NONE) pl.F else o.commit }) }
    }

  pure def newPin(n: str, w: Phone, pl: Payload): Set[(str, int, int)] =
    if (w.store.keys().contains(pl.id) and w.store.get(pl.id).commit != NONE) Set()
    else Set((n, pl.id, pl.F))

  pure def keptBy(n: str, applied: List[Move]): Set[(str, int, int)] =
    applied.foldl(Set(), (a, m) => a.union(Set((n, m.key, m.fol))))

  pure def setPhone(st: State, n: str, p: Phone): State = { ...st, ph: st.ph.set(n, p) }

  // One side writes its plan and the peer under T as p2; every save that
  // gives a contact a new key puts D12's item, carrying the payload's
  // chain, for its sibling in the same transaction, moved or not.
  pure def writtenAs(st: State, n: str, plan: Plan, pl: Payload, t: int, emits: bool, p2: Phone): State = {
    val sib = sibling(n)
    val sibItem = { to: sib, moves: pl.chain, id: pl.id, F: pl.F, shared: t }
    {
      ...setPhone(st, n, p2),
      keptEver: st.keptEver.union(keptBy(n, plan.applied)),
      pins: st.pins.union(newPin(n, plan.w, pl)),
      acceptedRetired: st.acceptedRetired or st.ph.get(n).retired.contains(pl.id),
      items: if (emits and sib != "") st.items.union(Set(sibItem)) else st.items,
    }
  }

  pure def written(st: State, n: str, plan: Plan, pl: Payload, t: int, emits: bool): State =
    writtenAs(st, n, plan, pl, t, emits, save(plan.w, pl, t))

  pure def unwritten(st: State, n: str, plan: Plan): State =
    if (WRITE_PLAN_ON_REFUSAL and not(plan.ok)) {
      ...setPhone(st, n, plan.w),
      keptEver: st.keptEver.union(keptBy(n, plan.w.kept.keys().map(k => { key: k, fol: plan.w.kept.get(k) }).fold(List(), (l, m) => l.append(m)))),
    } else st

  // ── Moves (D6) ──
  pure def afterOwnerMove(st: State, revealed: int, f: int): State = {
    val mv = { key: revealed, fol: commit(f) }
    {
      ...st,
      fresh: st.fresh + 1,
      ownerNext: st.ownerNext.union(Set((revealed, f))),
      ownerRetired: st.ownerRetired.union(st.ownerNext.filter(x => x._2 == revealed).map(x => x._1)),
      honestMoves: st.honestMoves.union(Set(mv)),
      ownerMoves: st.ownerMoves.union(Set(mv)),
      broadcasts: st.broadcasts.union(Set((revealed, commit(f)))),
      last: NO_EX,
    }
  }

  pure def moved(p: Phone, f: int): Phone =
    { ...p, ident: p.nextK, nextK: f, chain: p.chain.append({ key: p.nextK, fol: commit(f) }) }

  // A root with the app password moves from its wrapped next seed and, as
  // every move, shows a new sheet for the following seed (D6 step 3). The
  // old sheet still holds the revealed seed (D10).
  action rootMove(n: str): bool = {
    val p = s.ph.get(n)
    val f = s.fresh
    all {
      p.ident != NONE,
      p.pw,
      f <= MAX_KEY,
      s' =
        if (OWNER.contains(n)) {
          val st = setPhone(afterOwnerMove(s, p.nextK, f), n, moved(p, f))
          { ...st, sheets: st.sheets.union(Set(f)) }
        }
        else {
          ...setPhone(s, n, moved(p, f)),
          fresh: f + 1,
          honestMoves: s.honestMoves.union(Set({ key: p.nextK, fol: commit(f) })),
          broadcasts: s.broadcasts.union(Set((p.nextK, commit(f)))),
          last: NO_EX,
        },
    }
  }

  // The owner types a paper sheet holding next key k (D10). An empty
  // install knows no contacts, no old key and no chain; its chain is this
  // move alone. A running install takes only the sheet of its own next
  // key (D6 step 1). A new sheet is shown for the following seed.
  action sheetMove(n: str, k: int): bool = {
    val p = s.ph.get(n)
    val f = s.fresh
    all {
      OWNER.contains(n),
      s.sheets.contains(k),
      p.ident == NONE or p.nextK == k,
      f <= MAX_KEY,
      s' = {
        val p2 = if (p.ident == NONE) { ...phone(NONE, k, false) } else p
        val st = setPhone(afterOwnerMove(s, k, f), n, moved(p2, f))
        { ...st, sheets: st.sheets.union(Set(f)) }
      },
    }
  }

  // ── The chain exchange (E12) between two honest phones ──
  // How many of the sender's moves the receiver missed: from the oldest
  // move whose key's commitment a contact holds and whose move the
  // receiver has not applied (an entry pinned on an applied key's
  // commitment missed nothing; see finding_a_copied_pin_after_the_move).
  pure def missedFrom(c: List[Move], r: Phone): Set[int] =
    c.indices().filter(j => and {
      not(r.kept.keys().contains(c[j].key)),
      r.store.keys().exists(e => r.store.get(e).commit == commit(c[j].key)),
    })

  pure def behindOf(c: List[Move], r: Phone): int = {
    val n = c.length()
    val hits = missedFrom(c, r)
    if (hits.size() == 0) -1 else n - hits.fold(n, (m, j) => if (j < m) j else m)
  }

  pure def matchedKey(c: List[Move], r: Phone): int = {
    val n = c.length()
    val hits = missedFrom(c, r)
    val j0 = hits.fold(n, (m, j) => if (j < m) j else m)
    if (hits.size() == 0) NONE
    else r.store.keys().filter(e => r.store.get(e).commit == commit(c[j0].key)).fold(NONE, (a, e) => e)
  }

  action hover(p: str, q: str, o: Outcome): bool = {
    val pp = s.ph.get(p)
    val qq = s.ph.get(q)
    val plP = payload(pp)
    val plQ = payload(qq)
    val atQ = check(qq, plP)
    val atP = check(pp, plQ)
    val t = s.nextShared
    val chainEx = (atQ.ok and plP.chain.length() > 0) or (atP.ok and plQ.chain.length() > 0)
    // A phone finalizes only on the peer's verified confirm.
    val pWrites = atP.ok and (atQ.ok or FINALIZE_WITHOUT_PEER_CONFIRM) and o != SecondOnly
    val qWrites = atQ.ok and (atP.ok or FINALIZE_WITHOUT_PEER_CONFIRM) and o != FirstOnly
    val st1 = if (pWrites) written(s, p, atP, plQ, t, true) else unwritten(s, p, atP)
    val st2 = if (qWrites) written(st1, q, atQ, plP, t, true) else unwritten(st1, q, atQ)
    val oldK = matchedKey(pp.chain, qq)
    all {
      p != q,
      pp.ident != NONE,
      qq.ident != NONE,
      pp.ident != qq.ident,
      s' = {
        ...st2,
        nextShared: t + 1,
        broadcasts: st2.broadcasts.union(Set((plP.id, plP.F), (plQ.id, plQ.F))),
        last: {
          kind:
            if (o == Both and (pWrites or qWrites)) (if (chainEx) "complete" else "plain")
            else if (pWrites or qWrites) "partial"
            else if (atP.ok and atQ.ok) "partial"
            else "refused",
          a: p,
          b: q,
          shared: t,
          preA: pp,
          preB: qq,
          behind: behindOf(pp.chain, qq),
          heldB: atQ.held,
          oldKey: oldK,
          oldEntry: if (oldK == NONE) NO_ENTRY else qq.store.get(oldK),
          reason: if (atQ.why != "") atQ.why else atP.why,
          rkey: if (atQ.why != "") atQ.wkey else atP.wkey,
        },
      },
    }
  }

  // A QR, Glance, NFC or Link exchange: no broadcast, so no commitment and
  // no chain (D8). It still refuses a retired key (D11), and fails with a
  // contact either phone blocked, as every exchange does (In-Person
  // Exchange E8). Its new key goes to a sibling in an item with no chain
  // and no broadcast (D12).
  action qrExchange(p: str, q: str): bool = {
    val pp = s.ph.get(p)
    val qq = s.ph.get(q)
    val t = s.nextShared
    def plain(r: Phone, id: int): Phone = {
      val e = if (r.store.keys().contains(id)) { ...r.store.get(id), shared: t } else { commit: NONE, shared: t, blocked: false }
      { ...r, store: r.store.put(id, e) }
    }
    def qrItems(n: str, id: int): Set[Item] =
      if (sibling(n) == "") Set() else Set({ to: sibling(n), moves: List(), id: id, F: NONE, shared: t })
    all {
      p != q,
      pp.ident != NONE,
      qq.ident != NONE,
      pp.ident != qq.ident,
      SKIP_RETIRED_CHECK or not(pp.retired.contains(qq.ident) or qq.retired.contains(pp.ident)),
      not(pp.store.keys().contains(qq.ident) and pp.store.get(qq.ident).blocked),
      not(qq.store.keys().contains(pp.ident) and qq.store.get(pp.ident).blocked),
      s' = {
        ...setPhone(setPhone(s, p, plain(pp, qq.ident)), q, plain(qq, pp.ident)),
        items: s.items.union(qrItems(p, qq.ident)).union(qrItems(q, pp.ident)),
        nextShared: t + 1,
        acceptedRetired: s.acceptedRetired or pp.retired.contains(qq.ident) or qq.retired.contains(pp.ident),
        last: NO_EX,
      },
    }
  }

  // ── The attacker ──
  // A payload the attacker can show in person: under a key it holds, with
  // moves that are honest or signed by keys it holds, naming any
  // commitment.
  pure def forgeable(st: State, pl: Payload): bool = and {
    held(st).contains(pl.id),
    pl.chain.indices().forall(i => st.honestMoves.contains(pl.chain[i]) or held(st).contains(pl.chain[i].key)),
  }

  action attackerHover(c: str, pl: Payload): bool = {
    val r = s.ph.get(c)
    val plan = check(r, pl)
    val t = s.nextShared
    all {
      r.ident != NONE,
      forgeable(s, pl),
      s' = {
        ...(if (plan.ok) written(s, c, plan, pl, t, true) else unwritten(s, c, plan)),
        nextShared: t + 1,
        last:
          if (plan.ok) { ...NO_EX, b: c, reason: plan.why, rkey: plan.wkey }
          else { ...NO_EX, kind: "refused", a: c, b: c, preA: r, preB: r, reason: plan.why, rkey: plan.wkey },
      },
    }
  }

  // A remote registry push or broadcast (A4b): it updates a contact held
  // under its key, refuses a retired key, and never replaces a commitment.
  action broadcastPush(c: str, id: int, f: int): bool = {
    val r = s.ph.get(c)
    all {
      r.ident != NONE,
      s.broadcasts.contains((id, f)) or held(s).contains(id),
      r.store.keys().contains(id),
      SKIP_RETIRED_CHECK or not(r.retired.contains(id)),
      BROADCAST_REPLACES_COMMITMENT or r.store.get(id).commit == NONE or r.store.get(id).commit == f,
      s' = {
        ...setPhone(s, c, if (BROADCAST_REPLACES_COMMITMENT) { ...r, store: r.store.put(id, { ...r.store.get(id), commit: f }) } else r),
        acceptedRetired: s.acceptedRetired or r.retired.contains(id),
        last: NO_EX,
      },
    }
  }

  // ── A sibling's move item (D12), delivered, reordered or replayed ──
  action syncItem(it: Item): bool = {
    val d = s.ph.get(it.to)
    val plan = checkItem(d, it)
    val pl = { id: it.id, F: it.F, chain: it.moves }
    all {
      s.items.contains(it),
      d.ident != NONE,
      s' = {
        ...(if (plan.ok) writtenAs(s, it.to, plan, pl, it.shared, false, saveItem(d, plan.w, pl, it.shared)) else s),
        delivered: s.delivered.union(Set(it)),
        itemRevived: s.itemRevived or (plan.ok and d.tombs.contains(it.id)),
        split: s.split or Set(TWO_SUCCESSORS, TWO_CONTACTS).contains(plan.why),
        last: NO_EX,
      },
    }
  }

  pure def touchesSiblings(c: str): bool = c == "A" or c == "A2"

  action block(c: str, k: int): bool = {
    val r = s.ph.get(c)
    all {
      r.store.keys().contains(k),
      s' = {
        ...setPhone(s, c, { ...r, store: r.store.put(k, { ...r.store.get(k), blocked: true }) }),
        unsynced: s.unsynced or touchesSiblings(c),
        last: NO_EX,
      },
    }
  }

  // A contact c deletes forgets what was pinned on it, so that a contact
  // saved later under the same key answers for its own pin only.
  pure def unpinned(st: State, c: str, k: int): Set[(str, int, int)] =
    st.pins.filter(x => not(x._1 == c and x._2 == k))

  // An identity revocation received: only a tombstone remains (D8), which
  // refuses the key's items (D12, check 1). It is
  // signed by the key it revokes (C): the owner sends it for a key it has
  // left, or whoever holds a copy of that key does. A revocation of a key
  // an install still lives on is the deletion path's, after which that
  // identity is not used again, so it is not one of the steps here.
  action revoke(c: str, k: int): bool = {
    val r = s.ph.get(c)
    all {
      r.store.keys().contains(k),
      held(s).contains(k) or not(PHONES.exists(n => s.ph.get(n).ident == k)),
      s' = {
        ...setPhone(s, c, { ...r, store: r.store.keys().exclude(Set(k)).mapBy(e => r.store.get(e)), tombs: r.tombs.union(Set(k)) }),
        pins: unpinned(s, c, k),
        unsynced: s.unsynced or touchesSiblings(c),
        last: NO_EX,
      },
    }
  }

  // The keys of the kept moves that led to contact x: the move revealing
  // x, and back along the followings through keys no contact holds any
  // more, as far as they go: one step per kept move reaches the oldest
  // (the text keeps moves with their contact; the model keeps them by
  // key, and a held key's move belongs to the contact under it).
  pure def keptInto(r: Phone, x: int): Set[int] =
    r.kept.keys().fold(Set(x), (acc, i) => acc.union(r.kept.keys().filter(k =>
      acc.contains(keyOf(r.kept.get(k))) and not(r.store.keys().contains(k)))))
      .intersect(r.kept.keys())

  // The person removes a contact (D7, two successors): the moves kept with
  // it go with it, the keys it retired stay retired.
  action remove(c: str, k: int): bool = {
    val r = s.ph.get(c)
    val gone = keptInto(r, k)
    all {
      r.store.keys().contains(k),
      s' = {
        ...setPhone(s, c, {
          ...r,
          store: r.store.keys().exclude(Set(k)).mapBy(e => r.store.get(e)),
          kept: r.kept.keys().exclude(gone).mapBy(e => r.kept.get(e)),
        }),
        keptEver: s.keptEver.filter(x => not(x._1 == c and gone.contains(x._2))),
        pins: unpinned(s, c, k),
        unsynced: s.unsynced or touchesSiblings(c),
        last: NO_EX,
      },
    }
  }

  action init = s' = {
    ph: Map(
      "O" -> phone(KEY_O, 11, true),
      "S1" -> NO_PHONE,
      "S2" -> NO_PHONE,
      "A" -> phone(KEY_A, 5, false),
      "A2" -> phone(KEY_A, 5, false),
      "B" -> phone(KEY_B, 6, true),
    ),
    fresh: FIRST_FRESH,
    nextShared: 1000,
    sheets: Set(11),
    ownerNext: Set((KEY_O, 11)),
    ownerRetired: Set(),
    honestMoves: Set(),
    ownerMoves: Set(),
    broadcasts: Set((KEY_O, commit(11)), (KEY_A, commit(5)), (KEY_B, commit(6))),
    items: Set(),
    keptEver: Set(),
    pins: Set(),
    acceptedRetired: false,
    last: NO_EX,
    delivered: Set(),
    unsynced: false,
    split: false,
    itemRevived: false,
  }

  // The step is split so that each part draws few values: Quint's
  // simulator slowed a hundredfold with all of them in one action.
  action honestStep = {
    nondet p = PHONES.oneOf()
    nondet q = PHONES.oneOf()
    nondet o = Set(Both, FirstOnly, SecondOnly).oneOf()
    any { hover(p, q, Both), hover(p, q, o), rootMove(p), qrExchange(p, q) }
  }

  action sheetStep = {
    nondet p = OWNER.oneOf()
    nondet k = s.sheets.oneOf()
    sheetMove(p, k)
  }

  action adminStep = {
    nondet q = PHONES.oneOf()
    nondet k = 1.to(MAX_KEY).oneOf()
    any { block(q, k), revoke(q, k), remove(q, k) }
  }

  action pushStep = {
    nondet q = PHONES.oneOf()
    nondet b = s.broadcasts.union(held(s).map(h => (h, commit(KEY_X_NEXT)))).oneOf()
    broadcastPush(q, b._1, b._2)
  }

  action syncStep = all { s.items != Set(), nondet it = s.items.oneOf() syncItem(it) }

  // Honest segments of every chain a phone holds, at most CHAIN_MAX long.
  pure def segmentsOf(c: List[Move]): Set[List[Move]] =
    0.to(c.length() - 1).map(a => 1.to(CHAIN_MAX).map(l =>
      c.slice(a, if (a + l < c.length()) a + l else c.length()))).flatten()
  def segments: Set[List[Move]] = PHONES.map(n => segmentsOf(s.ph.get(n).chain)).flatten()
  pure def lastOf(c: List[Move]): Move = c[c.length() - 1]
  pure def keyOf(c: int): int = c - 100

  // The attacker's own payloads: no chain, one move or two moves, each
  // under keys it holds, naming any commitment.
  action attackerOwn = {
    nondet q = PHONES.oneOf()
    nondet n = 0.to(2).oneOf()
    nondet h1 = held(s).oneOf()
    nondet h2 = held(s).oneOf()
    nondet f = ALL_COMMITS.oneOf()
    val own =
      if (n == 0) List()
      else if (n == 1) List({ key: h1, fol: f })
      else List({ key: h1, fol: commit(h2) }, { key: h2, fol: f })
    val pl = if (n == 0) { id: h1, F: f, chain: own } else { id: lastOf(own).key, F: lastOf(own).fol, chain: own }
    attackerHover(q, pl)
  }

  // A replayed honest payload, re-signed with a held key's device keys.
  action attackerReplay = {
    nondet q = PHONES.oneOf()
    nondet seg = segments.filter(c => held(s).contains(lastOf(c).key)).oneOf()
    attackerHover(q, { id: lastOf(seg).key, F: lastOf(seg).fol, chain: seg })
  }

  // An honest segment continued by a move under the held key it commits to.
  action attackerForge = {
    nondet q = PHONES.oneOf()
    nondet seg = segments.filter(c => CHAIN_MAX > c.length() and held(s).contains(keyOf(lastOf(c).fol))).oneOf()
    nondet f = ALL_COMMITS.oneOf()
    val ch = seg.append({ key: keyOf(lastOf(seg).fol), fol: f })
    attackerHover(q, { id: lastOf(ch).key, F: f, chain: ch })
  }

  action step = any {
    honestStep,
    sheetStep,
    adminStep,
    pushStep,
    syncStep,
    attackerOwn,
    attackerReplay,
    attackerForge,
  }

  // ── Properties ──

  // 1. After a completed chain exchange both stores hold the same shared
  // key for each other (rows 1 to 7).
  pure def holdsWith(st: State, n: str, peer: str, t: int): bool = {
    val r = st.ph.get(n)
    val id = st.ph.get(peer).ident
    r.store.keys().contains(id) and r.store.get(id).shared == t
  }
  val stores_agree_after_a_chain_exchange =
    s.last.kind != "complete" or (holdsWith(s, s.last.a, s.last.b, s.last.shared) and holdsWith(s, s.last.b, s.last.a, s.last.shared))

  // 1. Row 8: after a refused exchange neither store changed.
  val refused_exchange_changes_nothing =
    s.last.kind != "refused" or (s.ph.get(s.last.a) == s.last.preA and s.ph.get(s.last.b) == s.last.preB)

  // 2. No phone ever accepts a peer, an item or a broadcast under a key it
  // had retired: Hover, QR, a sibling's item, a broadcast.
  val retired_key_never_accepted_again = not(s.acceptedRetired)

  // 2. Stronger: no phone holds a contact under a key it retired, however it
  // got there (D7 step 3 and the check after the last j; the attacker_
  // trace on a chain that returns to its start).
  val no_contact_under_a_retired_key =
    PHONES.forall(n => s.ph.get(n).store.keys().intersect(s.ph.get(n).retired) == Set())

  // 3. One successor per revealed key: a phone never kept two moves with
  // different followings for one key.
  val one_successor_per_revealed_key =
    s.keptEver.forall(x => s.keptEver.forall(y => not(x._1 == y._1 and x._2 == y._2) or x._3 == y._3))

  // 3. A contact's commitment is the one pinned in person when it held
  // none, or the following of the move that brought it to its key.
  val commitment_changes_only_by_a_move =
    PHONES.forall(n => {
      val r = s.ph.get(n)
      r.store.keys().forall(k => {
        val c = r.store.get(k).commit
        c == NONE or s.pins.contains((n, k, c)) or (r.kept.keys().contains(k) and r.kept.get(k) == c)
      })
    })

  // 4. Once a phone applied the owner's move revealing k, nothing replaces
  // it, whatever keys the attacker holds.
  val applied_owner_move_is_final =
    s.keptEver.forall(x => not(s.ownerMoves.contains({ key: x._2, fol: x._3 })) or s.ph.get(x._1).kept.get(x._2) == x._3)

  // 4. No phone ever follows a move for an owner key that the owner did not
  // make. Stronger than the claim, and violated: the stated limit of a
  // contact two or more moves behind (limit_two_moves_behind_...), checked
  // as reachable.
  val no_contact_follows_a_forged_move =
    PHONES.forall(n => {
      val r = s.ph.get(n)
      r.kept.keys().forall(k => not(ownerKeys(s).contains(k)) or s.ownerMoves.contains({ key: k, fol: r.kept.get(k) }))
    })

  // 5. A contact that missed up to CHAIN_MAX of the sender's moves holds
  // the sender under its latest key after one complete exchange, and its
  // old key is retired.
  val catch_up_in_one_exchange =
    not(s.last.kind == "complete" and s.last.behind >= 1 and s.last.behind <= CHAIN_MAX)
      or (s.last.heldB and s.ph.get(s.last.b).retired.contains(s.last.oldKey))

  // 5. Past the bound the contact is new: the entry that missed more than
  // CHAIN_MAX moves is unchanged and not retired. (The phone may still
  // hold the sender through another entry pinned later.)
  val past_the_bound_is_a_new_contact =
    not(s.last.kind == "complete" and s.last.behind > CHAIN_MAX) or {
      val r = s.ph.get(s.last.b)
      and {
        r.store.keys().contains(s.last.oldKey),
        r.store.get(s.last.oldKey) == s.last.oldEntry,
        not(r.retired.contains(s.last.oldKey)),
      }
    }

  // 7. The two-successors refusal needs two moves signed by one key: the
  // attacker holds that key, or two honest installs each made one (two
  // recoveries from one sheet). A party holding neither cannot cause it.
  val two_successors_needs_two_signed_moves =
    s.last.reason != TWO_SUCCESSORS
      or held(s).contains(s.last.rkey)
      or s.honestMoves.filter(m => m.key == s.last.rkey).size() >= 2

  // 8. Siblings A and A2 end with the key of the latest exchange in every
  // order of arrival: once every item was delivered, a contact both hold
  // under one commitment has one shared key at both. Read on runs where no
  // block, revocation or removal touched them (see `unsynced`). Siblings
  // shown two commitments for one identity each keep the first (D1) and
  // drop the other's items (D12): the attacker_ trace on equivocation.
  // Siblings that applied two successors for one key, or one of which
  // holds a copied commitment that matches as well, drop the other's
  // items, and the contact those moves reach can differ, also under one
  // commitment (D12): `split`, the two limit_ traces on siblings. The
  // property compares the keys both hold: a sibling can hold the owner's
  // older key as a second contact until its next exchange with the owner
  // (D12), the limit_ traces on items out of order and on different keys.
  pure def agreeOn(a: Phone, a2: Phone, k: int): bool = or {
    a.store.get(k).blocked,
    a2.store.get(k).blocked,
    a.store.get(k).commit != a2.store.get(k).commit,
    a.store.get(k).shared == a2.store.get(k).shared,
  }
  val siblings_agree_on_the_latest_key = {
    val a = s.ph.get("A")
    val a2 = s.ph.get("A2")
    or {
      s.unsynced,
      s.split,
      s.items.exclude(s.delivered) != Set(),
      a.store.keys().intersect(a2.store.keys()).forall(k => agreeOn(a, a2, k)),
    }
  }

  // 8. D12, check 1: no sibling's item brings back a contact whose identity
  // revocation the sibling holds.
  val no_item_revives_a_revoked_contact = not(s.itemRevived)

  // 2. No phone retires a key an owner install lives on unless another
  // install has left that key (two recoveries from one sheet): the thief
  // cannot make a phone retire the owner's current key.
  val retires_a_live_owner_key_only_once_left =
    PHONES.forall(n => OWNER.forall(o => {
      val k = s.ph.get(o).ident
      not(s.ph.get(n).retired.contains(k)) or s.ownerRetired.contains(k)
    }))

  // Witnesses, expected violated: the sampled runs reach the states the
  // properties speak of, so the invariants above are not vacuous.
  val witness_two_successors_refused = s.last.reason != TWO_SUCCESSORS
  val witness_siblings_synced_on_a_moved_owner = {
    val o = s.ph.get("O").ident
    not(and {
      not(s.unsynced),
      not(s.split),
      s.items.exclude(s.delivered) == Set(),
      o != KEY_O,
      s.ph.get("A").store.keys().contains(o),
      s.ph.get("A2").store.keys().contains(o),
    })
  }
  val witness_two_missed_moves_caught_up =
    not(s.last.kind == "complete" and s.last.behind == 2 and s.last.heldB)
  val witness_past_the_bound = not(s.last.kind == "complete" and s.last.behind > CHAIN_MAX)
  val witness_one_side_finalized = not(s.last.kind == "partial")
  val witness_chain_exchange_refused =
    not(s.last.kind == "refused" and s.last.a != s.last.b and (s.last.preA.chain.length() > 0 or s.last.preB.chain.length() > 0))

  // Every invariant above that the text keeps; each trace below ends in it.
  val text_invariants = and {
    stores_agree_after_a_chain_exchange,
    refused_exchange_changes_nothing,
    retired_key_never_accepted_again,
    no_contact_under_a_retired_key,
    one_successor_per_revealed_key,
    commitment_changes_only_by_a_move,
    applied_owner_move_is_final,
    catch_up_in_one_exchange,
    past_the_bound_is_a_new_contact,
    two_successors_needs_two_signed_moves,
    siblings_agree_on_the_latest_key,
    retires_a_live_owner_key_only_once_left,
    no_item_revives_a_revoked_contact,
  }

  // ── Witness traces (`quint test --match=<prefix>`) ──
  // Keys: the owner starts at 10 committed to 11; each move draws the next
  // fresh key (12, 13, ...). A shared key is 1000 and up.

  run pinned =
    init.then(hover("O", "A", Both)).then(hover("O", "B", Both))
      .expect(s.ph.get("A").store.get(KEY_O).commit == commit(11))

  run row1_pinned_one_move_behind =
    pinned.then(rootMove("O")).then(hover("O", "A", Both))
      .expect(and {
        s.last.kind == "complete",
        s.last.heldB,
        stores_agree_after_a_chain_exchange,
        s.ph.get("A").store.keys() == Set(11),
        s.ph.get("A").store.get(11).commit == commit(12),
        s.ph.get("A").retired == Set(KEY_O),
      })
      .expect(text_invariants)

  run row2_pinned_missed_two_moves =
    pinned.then(rootMove("O")).then(rootMove("O")).then(hover("O", "A", Both))
      .expect(and {
        s.last.kind == "complete",
        s.last.behind == 2,
        stores_agree_after_a_chain_exchange,
        s.ph.get("A").store.keys() == Set(12),
        s.ph.get("A").retired == Set(KEY_O, 11),
      })
      .expect(text_invariants)

  run row3_caught_up =
    row1_pinned_one_move_behind.then(hover("O", "A", Both))
      .expect(and {
        s.last.kind == "complete",
        s.last.heldB,
        stores_agree_after_a_chain_exchange,
        s.ph.get("A").store.get(11).shared == s.last.shared,
      })
      .expect(text_invariants)

  run row4_unpinned =
    init.then(qrExchange("O", "A")).then(rootMove("O")).then(hover("O", "A", Both))
      .expect(and {
        s.last.kind == "complete",
        not(s.last.heldB),
        stores_agree_after_a_chain_exchange,
        s.ph.get("A").store.keys() == Set(KEY_O, 11),
        s.ph.get("A").store.get(KEY_O).commit == NONE,
        s.ph.get("A").retired == Set(),
      })
      .expect(text_invariants)

  run row4_revoked_before_the_move =
    pinned.then(rootMove("O")).then(revoke("A", KEY_O)).then(hover("O", "A", Both))
      .expect(and {
        s.last.kind == "complete",
        not(s.last.heldB),
        stores_agree_after_a_chain_exchange,
        s.ph.get("A").store.keys() == Set(11),
        s.ph.get("A").retired == Set(),
      })
      .expect(text_invariants)

  run row5_never_met =
    init.then(rootMove("O")).then(hover("O", "A", Both))
      .expect(and { s.last.kind == "complete", not(s.last.heldB), stores_agree_after_a_chain_exchange })
      .expect(text_invariants)

  run row6_owner_restored_from_the_sheet =
    pinned.then(sheetMove("S1", 11)).then(hover("S1", "A", Both))
      .expect(and {
        s.last.kind == "complete",
        s.last.heldB,
        stores_agree_after_a_chain_exchange,
        s.ph.get("S1").store.keys() == Set(KEY_A),
        s.ph.get("A").store.keys() == Set(11),
      })
      .expect(text_invariants)

  run row7_both_carry_chains =
    pinned.then(rootMove("O")).then(rootMove("B")).then(hover("O", "B", Both))
      .expect(and {
        s.last.kind == "complete",
        stores_agree_after_a_chain_exchange,
        s.ph.get("O").store.keys().contains(6),
        s.ph.get("O").retired == Set(KEY_B),
        s.ph.get("B").retired == Set(KEY_O),
      })
      .expect(text_invariants)

  run row8_a_check_fails =
    pinned.then(rootMove("O")).then(block("A", KEY_O)).then(hover("O", "A", Both))
      .expect(and { s.last.kind == "refused", refused_exchange_changes_nothing })
      .expect(text_invariants)

  // A lost last frame leaves only O with T; the next exchange heals it.
  run heal_lost_last_frame =
    pinned.then(rootMove("O")).then(hover("O", "A", FirstOnly))
      .expect(and {
        s.last.kind == "partial",
        holdsWith(s, "O", "A", s.last.shared),
        s.ph.get("A").store.keys() == Set(KEY_O),
      })
      .then(hover("O", "A", Both))
      .expect(and { s.last.kind == "complete", stores_agree_after_a_chain_exchange })
      .expect(text_invariants)

  // A save that fails on A after O finalized: A applied nothing.
  run heal_a_save_that_fails_after_the_peer_finalized =
    pinned.then(rootMove("O")).then(hover("A", "O", SecondOnly))
      .expect(s.ph.get("O").store.get(KEY_A).shared != s.ph.get("A").store.get(KEY_O).shared)
      .then(hover("O", "A", Both))
      .expect(and { s.last.kind == "complete", stores_agree_after_a_chain_exchange })
      .expect(text_invariants)

  // 5. Three moves missed, two sent: A is treated as new.
  run bound_three_moves_missed_is_a_new_contact =
    pinned.then(rootMove("O")).then(rootMove("O")).then(rootMove("O")).then(hover("O", "A", Both))
      .expect(and {
        s.last.kind == "complete",
        s.last.behind == 3,
        not(s.last.heldB),
        past_the_bound_is_a_new_contact,
        s.ph.get("A").store.keys() == Set(KEY_O, 13),
      })
      .expect(text_invariants)

  // 5. The receiver refuses a chain longer than the bound (E12 check 2);
  // the sender's cut is not what keeps it out. The thief replays three of
  // the owner's moves under the 13 the owner has left.
  run bound_a_chain_over_the_bound_is_refused =
    pinned.then(rootMove("O")).then(rootMove("O")).then(rootMove("O")).then(rootMove("O"))
      .then(attackerHover("A", { id: 13, F: commit(14), chain: List({ key: 11, fol: commit(12) }, { key: 12, fol: commit(13) }, { key: 13, fol: commit(14) }) }))
      .expect(and { s.last.kind == "refused", s.ph.get("A").store.keys() == Set(KEY_O), s.ph.get("A").kept == Map() })
      .expect(text_invariants)

  // D12: A's item brings A2 along; a replay of it changes nothing.
  pure val ITEM_1 = { to: "A2", moves: List({ key: 11, fol: commit(12) }), id: 11, F: commit(12), shared: 1002 }
  run sibling_item_applies_then_replays_as_nothing =
    init.then(hover("O", "A", Both)).then(hover("O", "A2", Both)).then(rootMove("O")).then(hover("O", "A", Both))
      .expect(s.items.contains(ITEM_1))
      .then(syncItem(ITEM_1))
      .expect(and {
        s.ph.get("A2").store.keys() == Set(11),
        s.ph.get("A2").store.get(11).shared == s.ph.get("A").store.get(11).shared,
        s.ph.get("A2").retired == Set(KEY_O),
      })
      .then(syncItem(ITEM_1))
      .expect(s.ph.get("A2").store.get(11).commit == commit(12))
      .expect(text_invariants)

  // 6. Two recoveries from one sheet: S1 and S2 reveal 11 with followings
  // 12 and 13; A keeps S1's, B keeps S2's, and A refuses S2.
  run limit_two_recoveries_from_one_sheet_split_contacts =
    pinned.then(sheetMove("S1", 11)).then(sheetMove("S2", 11))
      .then(hover("S1", "A", Both)).then(hover("S2", "B", Both))
      .expect(and {
        s.ph.get("A").kept.get(11) == commit(12),
        s.ph.get("B").kept.get(11) == commit(13),
      })
      .then(hover("S2", "A", Both))
      .expect(s.last.kind == "refused")
      .expect(text_invariants)

  // 6. When one of two recoveries from one sheet moves on, the key both
  // revealed is one an install left, and the thief may hold it, while the
  // other install still lives on it.
  run attacker_holds_a_key_one_of_two_recoveries_left =
    init.then(sheetMove("S1", 11)).then(sheetMove("S2", 11)).then(sheetMove("S1", 12))
      .expect(and { s.ph.get("S2").ident == 11, held(s).contains(11) })
      .expect(text_invariants)

  // 6. The old sheet after a root move: the root revealed 11 and showed a
  // new sheet for 12 (D6 step 3), but the old sheet still holds 11's seed.
  // A contact that applied the root's move refuses a second recovery from
  // it, for two successors; one that missed the move follows whichever it
  // meets first, and then refuses the root the same way.
  run limit_old_sheet_still_moves_a_contact_that_missed_the_move =
    pinned.then(rootMove("O")).then(hover("O", "A", Both))
      .expect(s.sheets == Set(11, 12))
      .then(sheetMove("S1", 11)).then(hover("S1", "B", Both))
      .expect(s.ph.get("B").kept.get(11) == commit(13))
      .then(hover("S1", "A", Both))
      .expect(and { s.last.kind == "refused", s.last.reason == TWO_SUCCESSORS, s.last.rkey == 11 })
      .then(hover("O", "B", Both))
      .expect(and { s.last.kind == "refused", s.last.reason == TWO_SUCCESSORS })
      .expect(text_invariants)

  // 6. A copied commitment pinned in person next to the real one blocks.
  run limit_copied_commitment_blocks =
    pinned.then(attackerHover("A", { id: KEY_X, F: commit(11), chain: List() }))
      .then(rootMove("O")).then(hover("O", "A", Both))
      .expect(and { s.last.kind == "refused", s.ph.get("A").store.keys() == Set(KEY_O, KEY_X) })
      .expect(text_invariants)

  // 6. Alone, the copied commitment carries the attacker's entry along: B
  // never met the owner, and B's contact 3 becomes the owner's 11.
  run limit_copied_commitment_rides_along =
    init.then(attackerHover("B", { id: KEY_X, F: commit(11), chain: List() }))
      .then(rootMove("O")).then(hover("O", "B", Both))
      .expect(and {
        s.last.kind == "complete",
        s.last.heldB,
        s.ph.get("B").store.keys() == Set(11),
        s.ph.get("B").retired == Set(KEY_X),
      })
      .expect(text_invariants)

  // 6. A contact holding no commitment pins what the first Hover shows: a
  // thief under the retired 10 gives B its own commitment 4.
  run limit_unpinned_contact_takes_the_thief_commitment =
    init.then(rootMove("O")).then(attackerHover("B", { id: KEY_O, F: commit(KEY_X_NEXT), chain: List() }))
      .expect(s.ph.get("B").store.get(KEY_O).commit == commit(KEY_X_NEXT))
      .expect(text_invariants)

  // 4. One move behind: the thief with the retired 10 rekeys A's entry
  // under 10, but cannot move it; the owner's move then retires 10 and the
  // thief is refused.
  run attacker_old_key_rekeys_a_contact_one_move_behind =
    pinned.then(rootMove("O"))
      .then(attackerHover("A", { id: KEY_O, F: commit(11), chain: List() }))
      .expect(s.ph.get("A").store.get(KEY_O).shared == 1002)
      .then(hover("O", "A", Both))
      .expect(and { s.ph.get("A").store.keys() == Set(11), s.ph.get("A").retired == Set(KEY_O) })
      .then(attackerHover("A", { id: KEY_O, F: commit(11), chain: List() }))
      .expect(s.ph.get("A").store.keys() == Set(11))
      .expect(text_invariants)

  // 4. The thief cannot reveal the next key 11 it does not hold.
  run attacker_cannot_reveal_the_next_key =
    pinned.then(rootMove("O"))
      .then(attackerHover("A", { id: 11, F: commit(KEY_X_NEXT), chain: List({ key: 11, fol: commit(KEY_X_NEXT) }) }))
      .fail()

  // 4. Nor a successor for a key A already applied: step 1 refuses it. The
  // thief holds the left key 11, so the refusal names two successors, the
  // same question the owner's exchange asks at a captured contact.
  run attacker_cannot_replace_an_applied_move =
    pinned.then(rootMove("O")).then(rootMove("O")).then(hover("O", "A", Both)).then(rootMove("O"))
      .then(attackerHover("A", { id: KEY_X, F: commit(KEY_X_NEXT), chain: List() }))
      .then(attackerHover("A", { id: KEY_X_NEXT, F: commit(KEY_X), chain: List({ key: 11, fol: commit(KEY_X_NEXT) }, { key: KEY_X_NEXT, fol: commit(KEY_X) }) }))
      .expect(and {
        applied_owner_move_is_final,
        s.ph.get("A").kept.get(11) == commit(12),
        s.last.reason == TWO_SUCCESSORS,
        s.last.rkey == 11,
      })
      .expect(text_invariants)

  // 6. Limit (D, S16): two moves behind, A waits for 11; the owner moved
  // past 11, so the thief holds it, reveals it with its own following, and
  // A follows the thief. The owner is then refused for two successors;
  // the person removes the contact, and the next exchange is a first one
  // that pins the owner's 12 and its commitment to 13.
  run limit_two_moves_behind_follows_the_thief_until_removed =
    pinned.then(rootMove("O")).then(rootMove("O"))
      .then(attackerHover("A", { id: 11, F: commit(KEY_X_NEXT), chain: List({ key: 11, fol: commit(KEY_X_NEXT) }) }))
      .expect(and { not(no_contact_follows_a_forged_move), s.ph.get("A").store.keys() == Set(11) })
      .then(hover("O", "A", Both))
      .expect(and {
        s.last.kind == "refused",
        s.last.reason == TWO_SUCCESSORS,
        s.last.rkey == 11,
        two_successors_needs_two_signed_moves,
      })
      .then(remove("A", 11))
      .expect(and { s.ph.get("A").kept == Map(), s.ph.get("A").retired == Set(KEY_O) })
      .then(hover("O", "A", Both))
      .expect(and {
        s.last.kind == "complete",
        not(s.last.heldB),
        stores_agree_after_a_chain_exchange,
        s.ph.get("A").store.keys() == Set(12),
        s.ph.get("A").store.get(12).commit == commit(13),
      })
      .expect(text_invariants)

  // 6. Removing a contact takes every move kept with it, however far back:
  // B's entry under the thief's 4 followed the thief to 3, the owner's 11
  // and four more of the owner's moves.
  run removal_takes_every_move_kept_with_the_contact =
    init.then(attackerHover("B", { id: KEY_X_NEXT, F: commit(KEY_X), chain: List() }))
      .then(attackerHover("B", { id: KEY_X, F: commit(11), chain: List({ key: KEY_X, fol: commit(11) }) }))
      .then(rootMove("O")).then(hover("O", "B", Both)).then(rootMove("O")).then(hover("O", "B", Both))
      .then(rootMove("O")).then(hover("O", "B", Both)).then(rootMove("O")).then(hover("O", "B", Both))
      .then(rootMove("O")).then(hover("O", "B", Both))
      .expect(and { s.ph.get("B").store.keys() == Set(15), s.ph.get("B").kept.keys() == Set(KEY_X, 11, 12, 13, 14, 15) })
      .then(remove("B", 15))
      .expect(and { s.ph.get("B").store.keys() == Set(), s.ph.get("B").kept == Map() })
      .expect(text_invariants)

  // 7. The same reason is not open to a party without the key: with 11
  // still the owner's, nobody but the owner signs a move for it.
  run attacker_without_the_key_cannot_cause_two_successors =
    row1_pinned_one_move_behind
      .then(attackerHover("A", { id: 11, F: commit(KEY_X_NEXT), chain: List({ key: 11, fol: commit(KEY_X_NEXT) }) }))
      .fail()

  // 7. A malformed chain under a held key is a plain refusal.
  run attacker_broken_chain_is_a_plain_refusal =
    row1_pinned_one_move_behind
      .then(attackerHover("A", { id: KEY_X, F: commit(KEY_X), chain: List({ key: KEY_X, fol: commit(KEY_X_NEXT) }) }))
      .expect(and { s.last.kind == "refused", s.last.reason == "", s.ph.get("A").store.keys() == Set(11) })
      .expect(text_invariants)

  // 7. A revocation is signed by the key it revokes: the thief cannot
  // revoke the 11 the owner still lives on (row4_revoked_before_the_move
  // revokes a key the owner left).
  run attacker_revokes_only_a_key_the_owner_left =
    row1_pinned_one_move_behind
      .expect(s.ph.get("A").store.keys() == Set(11))
      .then(revoke("A", 11).fail())

  // A QR exchange with a contact the phone blocked fails (E8).
  run plain_qr_with_a_blocked_contact_fails =
    init.then(qrExchange("O", "A")).then(block("A", KEY_O))
      .expect(and { s.ph.get("A").store.get(KEY_O).blocked, text_invariants })
      .then(qrExchange("O", "A").fail())

  // 6. Limit: an entry pinned in person on the commitment of a key whose
  // move A already applied is skipped by step 1 for good. Here the thief,
  // as 3, copies 11's commitment after A moved to 11; the owner's next
  // chain moves A's owner entry on and leaves 3 where it is, neither
  // moved nor retired.
  run limit_a_copied_pin_after_the_move_stays_behind =
    pinned.then(rootMove("O")).then(hover("O", "A", Both))
      .then(attackerHover("A", { id: KEY_X, F: commit(11), chain: List() }))
      .then(rootMove("O")).then(hover("O", "A", Both))
      .expect(and {
        s.last.kind == "complete",
        s.ph.get("A").store.keys() == Set(KEY_X, 12),
        s.ph.get("A").store.get(KEY_X).commit == commit(11),
        not(s.ph.get("A").retired.contains(KEY_X)),
      })
      .expect(text_invariants)

  // 8. D12: both siblings met the moved owner, A2 first (1002), then A
  // (1003). A's item reaches A2 with every move kept and a later stamp, so
  // A2 takes 1003; A2's item reaches A with an earlier one, and A keeps
  // 1003. The items from before the move name the retired 10 and drop.
  pure val ITEM_TO_A2 = { to: "A2", moves: List({ key: 11, fol: commit(12) }), id: 11, F: commit(12), shared: 1003 }
  pure val ITEM_TO_A = { to: "A", moves: List({ key: 11, fol: commit(12) }), id: 11, F: commit(12), shared: 1002 }
  pure val ITEM_TO_A2_FIRST = { to: "A2", moves: List(), id: KEY_O, F: commit(11), shared: 1000 }
  pure val ITEM_TO_A_FIRST = { to: "A", moves: List(), id: KEY_O, F: commit(11), shared: 1001 }
  run sibling_that_met_the_owner_first_takes_the_later_key =
    init.then(hover("O", "A", Both)).then(hover("O", "A2", Both)).then(rootMove("O"))
      .then(hover("O", "A2", Both)).then(hover("O", "A", Both))
      .expect(s.items == Set(ITEM_TO_A2, ITEM_TO_A, ITEM_TO_A2_FIRST, ITEM_TO_A_FIRST))
      .then(syncItem(ITEM_TO_A2)).then(syncItem(ITEM_TO_A))
      .then(syncItem(ITEM_TO_A2_FIRST)).then(syncItem(ITEM_TO_A_FIRST))
      .expect(and {
        s.ph.get("O").store.get(KEY_A).shared == 1003,
        s.ph.get("A").store.get(11).shared == 1003,
        s.ph.get("A2").store.get(11).shared == 1003,
        siblings_agree_on_the_latest_key,
      })
      .expect(text_invariants)

  // 8. The two orders: A meets the moved owner twice (1002, 1003); A2, still
  // pinned at 10, gets both items, the newer first or the older first, and
  // ends on 1003 either way.
  pure val ITEM_A2_1002 = { to: "A2", moves: List({ key: 11, fol: commit(12) }), id: 11, F: commit(12), shared: 1002 }
  pure val ITEM_A2_1003 = { to: "A2", moves: List({ key: 11, fol: commit(12) }), id: 11, F: commit(12), shared: 1003 }
  pure val ITEM_A2_1000 = { to: "A2", moves: List(), id: KEY_O, F: commit(11), shared: 1000 }
  pure val ITEM_A_1001 = { to: "A", moves: List(), id: KEY_O, F: commit(11), shared: 1001 }
  run twoItems =
    init.then(hover("O", "A", Both)).then(hover("O", "A2", Both)).then(rootMove("O"))
      .then(hover("O", "A", Both)).then(hover("O", "A", Both))
      .then(syncItem(ITEM_A2_1000)).then(syncItem(ITEM_A_1001))
      .expect(s.items == Set(ITEM_A2_1000, ITEM_A_1001, ITEM_A2_1002, ITEM_A2_1003))

  run sibling_two_items_newer_first =
    twoItems.then(syncItem(ITEM_A2_1003)).then(syncItem(ITEM_A2_1002))
      .expect(and {
        s.ph.get("A").store.get(11).shared == 1003,
        s.ph.get("A2").store.get(11).shared == 1003,
        s.ph.get("A2").retired == Set(KEY_O),
        siblings_agree_on_the_latest_key,
      })
      .expect(text_invariants)

  run sibling_two_items_older_first =
    twoItems.then(syncItem(ITEM_A2_1002)).then(syncItem(ITEM_A2_1003))
      .expect(and {
        s.ph.get("A2").store.get(11).shared == 1003,
        siblings_agree_on_the_latest_key,
      })
      .expect(text_invariants)

  // 8. Whoever holds an identity's key can show A and A2 two commitments.
  // Each sibling keeps the first it was given (D1) and drops the other's
  // item at the check after the last j, so their keys for it differ.
  pure val X_TO_A2 = { to: "A2", moves: List(), id: KEY_X, F: commit(KEY_X_NEXT), shared: 1000 }
  pure val X_TO_A = { to: "A", moves: List(), id: KEY_X, F: commit(KEY_B), shared: 1001 }
  run attacker_two_commitments_split_the_siblings =
    init.then(attackerHover("A", { id: KEY_X, F: commit(KEY_X_NEXT), chain: List() }))
      .then(attackerHover("A2", { id: KEY_X, F: commit(KEY_B), chain: List() }))
      .then(syncItem(X_TO_A2)).then(syncItem(X_TO_A))
      .expect(and {
        s.items.exclude(s.delivered) == Set(),
        s.ph.get("A").store.get(KEY_X) == { commit: commit(KEY_X_NEXT), shared: 1000, blocked: false },
        s.ph.get("A2").store.get(KEY_X) == { commit: commit(KEY_B), shared: 1001, blocked: false },
      })
      .expect(text_invariants)

  // Traces only: deliver the item for sibling d with shared key t.
  action syncTo(d: str, t: int): bool =
    syncItem(s.items.filter(it => it.to == d and it.shared == t).fold({ to: "", moves: List(), id: NONE, F: NONE, shared: NONE }, (a, it) => it))

  // 8. D12, check 1: A2 received the revocation of the 10 the owner left;
  // A's item from before, delivered again, does not bring 10 back.
  run sibling_item_under_a_revoked_key_drops =
    init.then(hover("O", "A", Both)).then(syncTo("A2", 1000)).then(rootMove("O")).then(revoke("A2", KEY_O))
      .expect(s.ph.get("A2").store.keys() == Set())
      .then(syncTo("A2", 1000))
      .expect(s.ph.get("A2").store.keys() == Set())
      .expect(text_invariants)

  // 8. Limit (D12): A met the owner at 10 (1000), then followed its move
  // to 11 (1001). A2 gets 1001 first, then 1000, and holds the left 10 as
  // a second contact beside 11; the thief, holding 10, reaches A2 under it
  // (1002). A2's next exchange with the owner folds 10 into 11.
  run limit_items_out_of_order_leave_the_older_key =
    init.then(hover("O", "A", Both)).then(rootMove("O")).then(hover("O", "A", Both))
      .then(syncTo("A2", 1001)).then(syncTo("A2", 1000))
      .expect(and {
        s.items.exclude(s.delivered) == Set(),
        s.ph.get("A").store.keys() == Set(11),
        s.ph.get("A2").store.keys() == Set(KEY_O, 11),
        siblings_agree_on_the_latest_key,
      })
      .then(attackerHover("A2", { id: KEY_O, F: commit(11), chain: List() }))
      .expect(s.ph.get("A2").store.get(KEY_O).shared == 1002)
      .then(hover("O", "A2", Both))
      .expect(and { s.ph.get("A2").store.keys() == Set(11), s.ph.get("A2").retired == Set(KEY_O) })
      .expect(text_invariants)

  // 8. Limit (D12): A2 met the owner at 11 (1000), A at 12 (1001). A2's
  // item reaches A, which never held 11, and A holds 11 beside 12; A's
  // item moves A2 from 11 to 12. A's next exchange with the owner folds
  // 11 into 12.
  run limit_siblings_met_the_owner_at_different_keys =
    init.then(rootMove("O")).then(hover("O", "A2", Both)).then(rootMove("O")).then(hover("O", "A", Both))
      .then(syncTo("A2", 1001)).then(syncTo("A", 1000))
      .expect(and {
        s.items.exclude(s.delivered) == Set(),
        not(s.unsynced),
        not(s.split),
        s.ph.get("A").store.keys() == Set(11, 12),
        s.ph.get("A2").store.keys() == Set(12),
        siblings_agree_on_the_latest_key,
      })
      .then(hover("O", "A", Both))
      .expect(and { s.ph.get("A").store.keys() == Set(12), s.ph.get("A").retired == Set(11) })
      .expect(text_invariants)

  // 8. Limit (D12): S1 and S2 recover from sheet 11, so 11 has two
  // successors, and S1 moves on to 12. A2 met S1 at 12 first and A the
  // old root at 10; then A meets S1 and follows 11 to 12, and A2 meets S2
  // and follows S2's 11. Each drops the other's item at step 1, and both
  // hold 12 under one commitment with different keys.
  run limit_two_successors_split_the_siblings_under_one_commitment =
    init.then(sheetMove("S1", 11)).then(sheetMove("S1", 12)).then(sheetMove("S2", 11))
      .then(hover("S1", "A2", Both)).then(syncTo("A", 1000))
      .then(hover("O", "A", Both)).then(syncTo("A2", 1001))
      .then(hover("S1", "A", Both)).then(hover("S2", "A2", Both))
      .then(syncTo("A2", 1002)).then(syncTo("A", 1003))
      .expect(and {
        s.items.exclude(s.delivered) == Set(),
        not(s.unsynced),
        s.split,
        s.ph.get("A").store.get(12) == { commit: commit(13), shared: 1002, blocked: false },
        s.ph.get("A2").store.get(12) == { commit: commit(13), shared: 1000, blocked: false },
      })
      .expect(text_invariants)

  // 8. Limit (D12): the thief pins a copy of 11's commitment at A2 alone,
  // after A followed the owner's move. A2 drops A's item at step 2, two
  // contacts matching, and stays at 10 while A holds the owner at 11.
  run limit_a_copied_commitment_at_one_sibling_splits_them =
    init.then(hover("O", "A", Both)).then(syncTo("A2", 1000))
      .then(rootMove("O")).then(hover("O", "A", Both))
      .then(attackerHover("A2", { id: KEY_X, F: commit(11), chain: List() }))
      .then(syncTo("A2", 1001)).then(syncTo("A", 1002))
      .expect(and {
        s.items.exclude(s.delivered) == Set(),
        not(s.unsynced),
        s.split,
        s.ph.get("A").store.keys() == Set(11, KEY_X),
        s.ph.get("A2").store.keys() == Set(KEY_O, KEY_X),
      })
      .expect(text_invariants)

  // 2. A chain that returns to the key it left would move a contact onto a
  // key the same plan retired; D7 step 3 refuses the whole plan.
  run attacker_cycle_back_to_a_retired_key_is_refused =
    init.then(attackerHover("B", { id: KEY_X, F: commit(KEY_X_NEXT), chain: List() }))
      .then(attackerHover("B", { id: KEY_X, F: commit(KEY_O), chain: List({ key: KEY_X_NEXT, fol: commit(KEY_X) }, { key: KEY_X, fol: commit(KEY_O) }) }))
      .expect(and {
        s.ph.get("B").store.keys() == Set(KEY_X),
        s.ph.get("B").store.get(KEY_X).commit == commit(KEY_X_NEXT),
        s.ph.get("B").retired == Set(),
        s.ph.get("B").kept == Map(),
      })
      .expect(text_invariants)

  // ── Sentinels: each mutated rule is caught by its invariant ──

  run sentinel_retired_key_accepted_again =
    row1_pinned_one_move_behind
      .then(attackerHover("A", { id: KEY_O, F: commit(11), chain: List() }))
      .expect(and { not(retired_key_never_accepted_again), not(no_contact_under_a_retired_key) })

  // A contact that moved on from 11 retired it, and D7 step 3 then refuses
  // any landing on 11 on its own; here A applied 11 and received the
  // revocation of 11, so 11 is kept but neither held nor retired, and only
  // step 1 stands between the thief's copied pin and a second successor.
  run sentinel_second_successor_kept =
    pinned.then(rootMove("O")).then(hover("O", "A", Both)).then(rootMove("O")).then(revoke("A", 11))
      .then(attackerHover("A", { id: KEY_X, F: commit(11), chain: List() }))
      .then(attackerHover("A", { id: 11, F: commit(KEY_X_NEXT), chain: List({ key: 11, fol: commit(KEY_X_NEXT) }) }))
      .expect(and { not(one_successor_per_revealed_key), not(applied_owner_move_is_final) })

  run sentinel_broadcast_replaces_commitment =
    pinned.then(rootMove("O")).then(broadcastPush("A", KEY_O, commit(KEY_X_NEXT)))
      .expect(not(commitment_changes_only_by_a_move))

  // A broadcast back to a commitment pinned on a removed contact under the
  // same key is a change too.
  run sentinel_broadcast_restores_a_removed_pin =
    init.then(attackerHover("B", { id: KEY_X, F: commit(KEY_X_NEXT), chain: List() })).then(remove("B", KEY_X))
      .then(attackerHover("B", { id: KEY_X, F: commit(5), chain: List() }))
      .then(broadcastPush("B", KEY_X, commit(KEY_X_NEXT)))
      .expect(not(commitment_changes_only_by_a_move))

  run sentinel_finalize_without_peer_confirm =
    pinned.then(rootMove("B")).then(block("B", KEY_O)).then(hover("O", "B", Both))
      .expect(and { s.last.kind == "complete", not(stores_agree_after_a_chain_exchange) })

  run sentinel_write_plan_on_refusal =
    pinned.then(rootMove("O")).then(rootMove("O"))
      .then(attackerHover("A", { id: KEY_X, F: commit(12), chain: List() }))
      .then(hover("O", "A", Both))
      .expect(and { s.last.kind == "refused", not(refused_exchange_changes_nothing) })

  // The same for the attacker's payload: its move for 11 moves A's 10 on,
  // and the next step refuses at A's own 3, which holds another
  // commitment.
  run sentinel_write_plan_on_an_attacker_refusal =
    pinned.then(rootMove("O")).then(rootMove("O"))
      .then(attackerHover("A", { id: KEY_X, F: commit(5), chain: List() }))
      .then(attackerHover("A", { id: KEY_X, F: commit(KEY_X_NEXT), chain: List({ key: 11, fol: commit(KEY_X) }, { key: KEY_X, fol: commit(KEY_X_NEXT) }) }))
      .expect(and { s.last.kind == "refused", s.ph.get("A").kept.keys() == Set(11), not(refused_exchange_changes_nothing) })

  run sentinel_one_move_per_exchange =
    pinned.then(rootMove("O")).then(rootMove("O")).then(hover("O", "A", Both))
      .expect(not(catch_up_in_one_exchange))

  run sentinel_cycle_lands_on_a_retired_key =
    init.then(attackerHover("B", { id: KEY_X, F: commit(KEY_X_NEXT), chain: List() }))
      .then(attackerHover("B", { id: KEY_X, F: commit(KEY_O), chain: List({ key: KEY_X_NEXT, fol: commit(KEY_X) }, { key: KEY_X, fol: commit(KEY_O) }) }))
      .expect(and { not(no_contact_under_a_retired_key), s.ph.get("B").store.keys() == Set(KEY_X) })

  run sentinel_item_ignores_tombstone =
    init.then(hover("O", "A", Both)).then(syncTo("A2", 1000)).then(rootMove("O")).then(revoke("A2", KEY_O))
      .then(syncTo("A2", 1000))
      .expect(and { s.ph.get("A2").store.keys() == Set(KEY_O), not(no_item_revives_a_revoked_contact) })

  run sentinel_last_arrival_wins =
    twoItems.then(syncItem(ITEM_A2_1003)).then(syncItem(ITEM_A2_1002))
      .expect(and { s.ph.get("A2").store.get(11).shared == 1002, not(siblings_agree_on_the_latest_key) })
}

// The text as it stands at spec 24d197c.
module as_specified {
  import identity_moves(
    SKIP_RETIRED_CHECK = false, ACCEPT_SECOND_SUCCESSOR = false, BROADCAST_REPLACES_COMMITMENT = false,
    FINALIZE_WITHOUT_PEER_CONFIRM = false, WRITE_PLAN_ON_REFUSAL = false, ONE_MOVE_PER_EXCHANGE = false,
    LAND_ON_RETIRED = false, LAST_ARRIVAL_WINS = false, ITEM_IGNORES_TOMBSTONE = false
  ).*
}

// Sentinel: no retired-key check (D11, E12 check 5, D12).
module skip_retired_check {
  import identity_moves(
    SKIP_RETIRED_CHECK = true, ACCEPT_SECOND_SUCCESSOR = false, BROADCAST_REPLACES_COMMITMENT = false,
    FINALIZE_WITHOUT_PEER_CONFIRM = false, WRITE_PLAN_ON_REFUSAL = false, ONE_MOVE_PER_EXCHANGE = false,
    LAND_ON_RETIRED = false, LAST_ARRIVAL_WINS = false, ITEM_IGNORES_TOMBSTONE = false
  ).*
}

// Sentinel: a move for an already-kept key with another following passes
// D7 phase two step 1.
module second_successor {
  import identity_moves(
    SKIP_RETIRED_CHECK = false, ACCEPT_SECOND_SUCCESSOR = true, BROADCAST_REPLACES_COMMITMENT = false,
    FINALIZE_WITHOUT_PEER_CONFIRM = false, WRITE_PLAN_ON_REFUSAL = false, ONE_MOVE_PER_EXCHANGE = false,
    LAND_ON_RETIRED = false, LAST_ARRIVAL_WINS = false, ITEM_IGNORES_TOMBSTONE = false
  ).*
}

// Sentinel: a broadcast replaces the held commitment (against A4b).
module broadcast_replaces {
  import identity_moves(
    SKIP_RETIRED_CHECK = false, ACCEPT_SECOND_SUCCESSOR = false, BROADCAST_REPLACES_COMMITMENT = true,
    FINALIZE_WITHOUT_PEER_CONFIRM = false, WRITE_PLAN_ON_REFUSAL = false, ONE_MOVE_PER_EXCHANGE = false,
    LAND_ON_RETIRED = false, LAST_ARRIVAL_WINS = false, ITEM_IGNORES_TOMBSTONE = false
  ).*
}

// Sentinel: a phone finalizes on its own checks, without the peer's confirm.
module finalize_alone {
  import identity_moves(
    SKIP_RETIRED_CHECK = false, ACCEPT_SECOND_SUCCESSOR = false, BROADCAST_REPLACES_COMMITMENT = false,
    FINALIZE_WITHOUT_PEER_CONFIRM = true, WRITE_PLAN_ON_REFUSAL = false, ONE_MOVE_PER_EXCHANGE = false,
    LAND_ON_RETIRED = false, LAST_ARRIVAL_WINS = false, ITEM_IGNORES_TOMBSTONE = false
  ).*
}

// Sentinel: a refusal keeps the plan written up to the failing step.
module partial_plan {
  import identity_moves(
    SKIP_RETIRED_CHECK = false, ACCEPT_SECOND_SUCCESSOR = false, BROADCAST_REPLACES_COMMITMENT = false,
    FINALIZE_WITHOUT_PEER_CONFIRM = false, WRITE_PLAN_ON_REFUSAL = true, ONE_MOVE_PER_EXCHANGE = false,
    LAND_ON_RETIRED = false, LAST_ARRIVAL_WINS = false, ITEM_IGNORES_TOMBSTONE = false
  ).*
}

// Sentinel: phase two applies one move per exchange.
module one_move_only {
  import identity_moves(
    SKIP_RETIRED_CHECK = false, ACCEPT_SECOND_SUCCESSOR = false, BROADCAST_REPLACES_COMMITMENT = false,
    FINALIZE_WITHOUT_PEER_CONFIRM = false, WRITE_PLAN_ON_REFUSAL = false, ONE_MOVE_PER_EXCHANGE = true,
    LAND_ON_RETIRED = false, LAST_ARRIVAL_WINS = false, ITEM_IGNORES_TOMBSTONE = false
  ).*
}

// Sentinel: a step may land a contact on a key retired in W (D7 step 3 and
// the check after the last j removed).
module land_on_retired {
  import identity_moves(
    SKIP_RETIRED_CHECK = false, ACCEPT_SECOND_SUCCESSOR = false, BROADCAST_REPLACES_COMMITMENT = false,
    FINALIZE_WITHOUT_PEER_CONFIRM = false, WRITE_PLAN_ON_REFUSAL = false, ONE_MOVE_PER_EXCHANGE = false,
    LAND_ON_RETIRED = true, LAST_ARRIVAL_WINS = false, ITEM_IGNORES_TOMBSTONE = false
  ).*
}

// Sentinel: a sibling takes the key of whichever item arrives last (D12's
// stamp order removed).
module last_arrival_wins {
  import identity_moves(
    SKIP_RETIRED_CHECK = false, ACCEPT_SECOND_SUCCESSOR = false, BROADCAST_REPLACES_COMMITMENT = false,
    FINALIZE_WITHOUT_PEER_CONFIRM = false, WRITE_PLAN_ON_REFUSAL = false, ONE_MOVE_PER_EXCHANGE = false,
    LAND_ON_RETIRED = false, LAST_ARRIVAL_WINS = true, ITEM_IGNORES_TOMBSTONE = false
  ).*
}

// Sentinel: a sibling takes an item under a key it holds a revocation's
// tombstone for (D12, check 1).
module item_ignores_tombstone {
  import identity_moves(
    SKIP_RETIRED_CHECK = false, ACCEPT_SECOND_SUCCESSOR = false, BROADCAST_REPLACES_COMMITMENT = false,
    FINALIZE_WITHOUT_PEER_CONFIRM = false, WRITE_PLAN_ON_REFUSAL = false, ONE_MOVE_PER_EXCHANGE = false,
    LAND_ON_RETIRED = false, LAST_ARRIVAL_WINS = false, ITEM_IGNORES_TOMBSTONE = true
  ).*
}
