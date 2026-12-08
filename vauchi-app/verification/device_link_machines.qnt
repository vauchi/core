// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

// The device-link initiator (host) and responder (joiner) machines in
// vauchi-app/src/orchestrator/ (#757, #808, #1528 Slice 9b), driven against
// each other over the relay's rendezvous slots with durable ceremony states,
// signed Ack/Refuse completion, and process crashes on either side.
//
// Crypto is left out (device_link.spthy covers it); this covers the durable
// states the two machines can end up in.
//
// One tick is 60 s: the QR lives LINK_QR_EXPIRY_SECONDS = 300 s and counts
// as expired only after that (`now > expires_at`); both machines use
// QR_WINDOW_SECS = 300 s as relay budget and slot lifetime; the host gives
// the user USER_CONFIRM_TIMEOUT_S = 60 s once a claim arrives. Deadlines
// fire at `now >= deadline`, as in `advance`.
//
// Run:
//   quint verify --max-steps=15 --main=reliable_relay --invariant=no_device_registered_for_a_failed_joiner
//   quint verify --max-steps=15 --main=lossy_relay --invariant=no_device_registered_for_a_failed_joiner
//   quint verify --max-steps=15 --main=lossy_relay --invariant=adopted_joiner_never_revoked_by_own_refusal
//   quint verify --max-steps=15 --main=lossy_relay --invariant=crash_converges_to_same_list
module device_link_machines {
  const RELAY_RELIABLE: bool
  const JOINER_MAY_CANCEL: bool
  const FINALIZE_CHECKS_QR_EXPIRY: bool
  const USE_ACK_PROTOCOL: bool

  pure val QR_EXPIRES_AT = 5
  pure val RELAY_TIMEOUT = 5
  pure val CONFIRM_TIMEOUT = 1
  pure val MAX_T = 11

  type Host = HPreparing | HAwaitingClaim | HAwaitingConfirmation | HFinalizing
            | HAwaitingCompletion | HCompleted | HFailed | HCancelled
  type HostDeviceState = DNone | DPendingPrepared | DPendingReleased | DActive | DRevoked
  type Joiner = JIdle | JScanning | JAwaitingResponse | JCompleted | JFailed | JCancelled
  type Reply = NoReply | Seed | Refusal
  type Completion = NoCompletion | Ack | JoinerRefuse

  type State = {
    now: int,
    host: Host,
    hostDeadline: int,
    confirmDeadline: int,
    channelDeadline: int,
    joiner: Joiner,
    joinerDeadline: int,
    claimPosted: bool,
    returnSlotExpiry: int,
    reply: Reply,
    completion: Completion,
    hostDevice: HostDeviceState,
    joinerAdopted: bool,
    ackOwed: bool,
    ownDeviceSyncDelivered: bool,
  }

  var s: State

  pure def min(a: int, b: int): int = if (a < b) a else b

  pure def hostTerminal(h: Host): bool = h == HCompleted or h == HFailed or h == HCancelled

  pure def joinerTerminal(j: Joiner): bool = j == JCompleted or j == JFailed or j == JCancelled

  // `refuse`: best effort, so a lost refusal leaves the joiner to its deadline.
  pure def refuse(st: State, ok: bool, outcome: Host): State =
    { ...st, host: outcome, reply: if (ok and st.now < st.returnSlotExpiry) Refusal else st.reply }

  val relayOutcomes: Set[bool] = if (RELAY_RELIABLE) Set(true) else Set(true, false)

  action init = s' = {
    now: 0,
    host: HPreparing,
    hostDeadline: 0,
    confirmDeadline: 0,
    channelDeadline: 0,
    joiner: JIdle,
    joinerDeadline: 0,
    claimPosted: false,
    returnSlotExpiry: 0,
    reply: NoReply,
    completion: NoCompletion,
    hostDevice: DNone,
    joinerAdopted: false,
    ackOwed: false,
    ownDeviceSyncDelivered: false,
  }

  action tick = all {
    s.now < MAX_T,
    s' = { ...s, now: s.now + 1 },
  }

  // DeviceLinkInitiatorMachine::advance
  action hostAdvance = {
    nondet ok = relayOutcomes.oneOf()
    nondet lostAfterSend = relayOutcomes.oneOf()
    all {
      not(hostTerminal(s.host)),
      s' = match s.host {
        | HPreparing =>
            if (ok) { ...s, host: HAwaitingClaim, hostDeadline: s.now + RELAY_TIMEOUT }
            else { ...s, host: HFailed }
        | HAwaitingClaim =>
            if (s.now >= s.hostDeadline) { ...s, host: HFailed }
            else if (not(ok)) { ...s, host: HFailed }
            else if (s.claimPosted)
              { ...s, host: HAwaitingConfirmation, confirmDeadline: s.now + CONFIRM_TIMEOUT }
            else s
        | HAwaitingConfirmation =>
            if (s.now >= s.confirmDeadline) refuse(s, ok, HFailed) else s
        // Fails at the QR's expiry before anything leaves (#808, T47).
        | HFinalizing =>
            if (FINALIZE_CHECKS_QR_EXPIRY and s.now >= QR_EXPIRES_AT) { ...s, host: HFailed }
            else if (not(USE_ACK_PROTOCOL)) (
              // Pre-9b behaviour: device turns active before any Ack.
              if (ok and s.now < s.returnSlotExpiry)
                { ...s, hostDevice: DActive, host: HCompleted, reply: Seed }
              else { ...s, hostDevice: DActive, host: HFailed }
            ) else (
              // Slice 9b: device starts pending (`DPendingReleased`) until signed Ack.
              if (ok and s.now < s.returnSlotExpiry)
                { ...s, hostDevice: DPendingReleased, host: HAwaitingCompletion,
                  channelDeadline: s.now + RELAY_TIMEOUT, reply: Seed }
              else if (lostAfterSend)
                // T55: answer lost after send -> Released(uncertain), stays pending, never revoked.
                { ...s, hostDevice: DPendingReleased, host: HAwaitingCompletion,
                  channelDeadline: s.now + RELAY_TIMEOUT,
                  reply: if (s.now < s.returnSlotExpiry) Seed else s.reply }
              else
                // T56: broker refused before store -> revoked immediately.
                { ...s, hostDevice: DRevoked, host: HFailed }
            )
        | HAwaitingCompletion =>
            if (ok and s.completion == Ack)
              { ...s, hostDevice: DActive, host: HCompleted, ackOwed: false }
            else if (ok and s.completion == JoinerRefuse) (
              // T44 & T60: revoke ONLY if still pending; ignore refusal once active.
              if (s.hostDevice == DPendingReleased)
                { ...s, hostDevice: DRevoked, host: HFailed }
              else
                { ...s, host: HCompleted }
            ) else if (s.now >= s.channelDeadline)
              // T45 / T55 / T57: channel deadline leaves device pending (unroutable).
              { ...s, host: HFailed }
            else s
        | _ => s
      },
    }
  }

  // confirm_manual does not look at the confirmation deadline.
  action hostConfirm = all {
    s.host == HAwaitingConfirmation,
    s' = { ...s, host: HFinalizing },
  }

  action hostDeny = {
    nondet ok = relayOutcomes.oneOf()
    all {
      s.host == HAwaitingConfirmation,
      s' = refuse(s, ok, HFailed),
    }
  }

  action hostCancel = {
    nondet ok = relayOutcomes.oneOf()
    all {
      not(hostTerminal(s.host)),
      s' = if (s.host == HAwaitingConfirmation) refuse(s, ok, HCancelled)
           else { ...s, host: HCancelled },
    }
  }

  // Host process restart mid-ceremony (T61): durable hostDevice alone survives;
  // Prepared is revoked on startup while Released stays pending.
  action hostCrash = all {
    not(hostTerminal(s.host)),
    s' = {
      ...s,
      host: HFailed,
      hostDevice: if (s.hostDevice == DPendingPrepared) DRevoked else s.hostDevice,
    },
  }

  // The invitation exists only while the host is in AwaitingClaim.
  action joinerScan = all {
    s.joiner == JIdle,
    s.host == HAwaitingClaim,
    s' = { ...s, joiner: JScanning },
  }

  // DeviceLinkResponderMachine::advance
  action joinerAdvance = {
    nondet ok = relayOutcomes.oneOf()
    nondet partOk = relayOutcomes.oneOf()
    all {
      s.joiner == JScanning or s.joiner == JAwaitingResponse,
      s' = match s.joiner {
        | JScanning =>
            if (s.now > QR_EXPIRES_AT) { ...s, joiner: JFailed }
            else if (ok and s.now < s.hostDeadline)
              { ...s, joiner: JAwaitingResponse, claimPosted: true,
                returnSlotExpiry: s.now + RELAY_TIMEOUT,
                joinerDeadline: min(s.now + RELAY_TIMEOUT, QR_EXPIRES_AT) }
            else { ...s, joiner: JFailed }
        // Polls before it looks at the deadline (#808).
        | JAwaitingResponse =>
            if (not(ok)) { ...s, joiner: JFailed }
            else match s.reply {
              | Seed =>
                  if (not(USE_ACK_PROTOCOL))
                    { ...s, joiner: JCompleted, joinerAdopted: true }
                  else if (partOk)
                    // Atomic adoption commits identity + ackOwed; sends signed Ack.
                    { ...s, joiner: JCompleted, joinerAdopted: true, ackOwed: true,
                      completion: if (ok) Ack else s.completion }
                  else
                    // T44: part corrupt/digest mismatch before adoption -> signed Refuse.
                    { ...s, joiner: JFailed,
                      completion: if (not(s.joinerAdopted)) JoinerRefuse else s.completion }
              | Refusal => { ...s, joiner: JFailed }
              | NoReply => if (s.now >= s.joinerDeadline) { ...s, joiner: JFailed } else s
            }
        | _ => s
      },
    }
  }

  // Joiner process restart mid-ceremony (T57, T61): adoption is one transaction,
  // so either nothing durable was saved (JFailed) or joinerAdopted survives.
  action joinerCrash = all {
    not(joinerTerminal(s.joiner)),
    s' = if (s.joinerAdopted) { ...s, joiner: JCompleted }
         else { ...s, joiner: JFailed },
  }

  // Joiner retries Ack or delivers its first signed own-device item after a
  // lost Ack / restart (T59, T60, Consult F1): turns a pending host entry active
  // and never emits JoinerRefuse.
  action deliverSignedOwnDeviceSync = all {
    USE_ACK_PROTOCOL,
    s.joinerAdopted,
    s.hostDevice == DPendingReleased or s.hostDevice == DActive,
    s' = {
      ...s,
      hostDevice: DActive,
      ackOwed: false,
      ownDeviceSyncDelivered: true,
    },
  }

  action joinerCancel = all {
    JOINER_MAY_CANCEL,
    not(joinerTerminal(s.joiner)),
    s' = { ...s, joiner: JCancelled },
  }

  action step = any {
    tick,
    hostAdvance,
    hostConfirm,
    hostDeny,
    hostCancel,
    hostCrash,
    joinerScan,
    joinerAdvance,
    joinerCrash,
    deliverSignedOwnDeviceSync,
    joinerCancel,
  }

  // @claim: S15
  // An adopted joiner always corresponds to a listed (pending or active) device
  // on the host — never unrecorded and never revoked.
  val joiner_seed_implies_registered: bool =
    s.joinerAdopted implies (s.hostDevice == DPendingReleased or s.hostDevice == DActive)

  // @claim: S15
  // The host never marks ACTIVE (routable to contacts) a device whose joiner
  // failed or cancelled. Under lossy_relay, an unconfirmed device stays
  // DPendingReleased (unroutable), never DActive.
  val no_device_registered_for_a_failed_joiner: bool =
    not(s.hostDevice == DActive and (s.joiner == JFailed or s.joiner == JCancelled))

  // @claim: S15
  // Once the joiner committed adoption, it can never be revoked by a refusal or
  // retry (T60).
  val adopted_joiner_never_revoked_by_own_refusal: bool =
    not(s.joinerAdopted and s.hostDevice == DRevoked)

  // @claim: S15
  // Conditional on a post-restart signed own-device item being delivered
  // (Consult F1, T59, T61), both devices converge on the exact same active list.
  val crash_converges_to_same_list: bool =
    s.ownDeviceSyncDelivered implies (s.joinerAdopted == (s.hostDevice == DActive))
}

// A relay that delivers everything and a joiner who waits.
module reliable_relay {
  import device_link_machines(
    RELAY_RELIABLE = true,
    JOINER_MAY_CANCEL = false,
    FINALIZE_CHECKS_QR_EXPIRY = true,
    USE_ACK_PROTOCOL = true
  ).*
}

// Failing control: without the host's expiry check (#808) and without the
// signed Ack protocol, violates no_device_registered_for_a_failed_joiner.
module before_808 {
  import device_link_machines(
    RELAY_RELIABLE = true,
    JOINER_MAY_CANCEL = false,
    FINALIZE_CHECKS_QR_EXPIRY = false,
    USE_ACK_PROTOCOL = false
  ).*
}

// Under a lossy relay with cancellations and crashes on either side, every
// Slice 9b agreement invariant holds.
module lossy_relay {
  import device_link_machines(
    RELAY_RELIABLE = false,
    JOINER_MAY_CANCEL = true,
    FINALIZE_CHECKS_QR_EXPIRY = true,
    USE_ACK_PROTOCOL = true
  ).*
}
