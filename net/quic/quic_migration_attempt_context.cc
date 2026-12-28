// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/quic/quic_migration_attempt_context.h"

#include <utility>

#include "base/check.h"
#include "base/metrics/histogram_functions.h"
#include "base/strings/strcat.h"
#include "net/quic/quic_chromium_packet_reader.h"
#include "net/quic/quic_chromium_packet_writer.h"
#include "net/quic/quic_session_state.rs.h"
#include "net/quic/quic_socket_config_step.h"

namespace net {

std::string_view QuicMigrationAttemptCauseToString(
    QuicMigrationAttemptCause cause) {
  switch (cause) {
    case QuicMigrationAttemptCause::kUnknown:
      return "Unknown";
    case QuicMigrationAttemptCause::kOnNetworkDisconnected:
      return "OnNetworkDisconnected";
    case QuicMigrationAttemptCause::kOnWriteError:
      return "OnWriteError";
    case QuicMigrationAttemptCause::kOnNetworkMadeDefault:
      return "OnNetworkMadeDefault";
    case QuicMigrationAttemptCause::kOnMigrateBackToDefaultNetwork:
      return "OnMigrateBackToDefaultNetwork";
    case QuicMigrationAttemptCause::kChangeNetworkOnPathDegrading:
      return "ChangeNetworkOnPathDegrading";
    case QuicMigrationAttemptCause::kChangePortOnPathDegrading:
      return "ChangePortOnPathDegrading";
    case QuicMigrationAttemptCause::kNewNetworkConnectedPostPathDegrading:
      return "NewNetworkConnectedPostPathDegrading";
    case QuicMigrationAttemptCause::kOnServerPreferredAddressAvailable:
      return "OnServerPreferredAddressAvailable";
    case QuicMigrationAttemptCause::kMultiPortPath:
      return "MultiPortPath";
    case QuicMigrationAttemptCause::kWaitForNewNetworkPostNetworkDisconnected:
      return "WaitForNewNetworkPostNetworkDisconnected";
    case QuicMigrationAttemptCause::kWaitForNewNetworkPostWriteError:
      return "WaitForNewNetworkPostWriteError";
  }
}

// static
void QuicMigrationAttemptContext::RecordIneligible(
    QuicMigrationAttemptCause cause,
    QuicMigrationAttemptIneligibleReason reason) {
  base::UmaHistogramEnumeration("Net.Quic.Migration.Attempt.Ineligible",
                                reason);
  base::UmaHistogramEnumeration(
      base::StrCat({"Net.Quic.Migration.Attempt.Ineligible.ByTrigger.",
                    QuicMigrationAttemptCauseToString(cause)}),
      reason);
}

// static
void QuicMigrationAttemptContext::RecordSuperseded(
    QuicMigrationAttemptCause cause,
    QuicMigrationAttemptCause superseded_by_cause) {
  base::UmaHistogramEnumeration("Net.Quic.Migration.Attempt.Superseded",
                                superseded_by_cause);
  base::UmaHistogramEnumeration(
      base::StrCat({"Net.Quic.Migration.Attempt.Superseded.ByTrigger.",
                    QuicMigrationAttemptCauseToString(cause)}),
      superseded_by_cause);
}

// static
void QuicMigrationAttemptContext::RecordWaitForNewNetworkDuration(
    QuicMigrationAttemptCause cause,
    base::TimeDelta duration) {
  CHECK(cause == QuicMigrationAttemptCause::
                     kWaitForNewNetworkPostNetworkDisconnected ||
        cause == QuicMigrationAttemptCause::kWaitForNewNetworkPostWriteError);
  base::UmaHistogramCustomTimes(
      "Net.Quic.Migration.Attempt.WaitForNewNetwork.Duration", duration,
      base::Milliseconds(1), base::Minutes(1), 50);
  base::UmaHistogramCustomTimes(
      base::StrCat({"Net.Quic.Migration.Attempt.WaitForNewNetwork.Duration."
                    "ByTrigger.",
                    QuicMigrationAttemptCauseToString(cause)}),
      duration, base::Milliseconds(1), base::Minutes(1), 50);
}

QuicMigrationAttemptContext::QuicMigrationAttemptContext(
    QuicMigrationAttemptCause cause,
    handles::NetworkHandle from_network,
    handles::NetworkHandle target_network,
    const quic::QuicSocketAddress& target_peer_address,
    std::unique_ptr<QuicChromiumPacketReader> reader,
    std::unique_ptr<QuicChromiumPacketWriter> writer,
    base::RepeatingCallback<bool()> is_session_alive,
    bool is_google_host)
    : cause_(cause),
      from_network_(from_network),
      target_network_(target_network),
      target_peer_address_(target_peer_address),
      attempt_(quic_session_state::new_attempt()),
      reader_(std::move(reader)),
      writer_(std::move(writer)),
      is_session_alive_(std::move(is_session_alive)),
      is_google_host_(is_google_host) {
  CHECK(reader_);
  CHECK(writer_);
  CHECK(is_session_alive_);
}

QuicMigrationAttemptContext::~QuicMigrationAttemptContext() {
  // TODO(crbug.com/557126867): Handle logging of multi-port path migrations via
  // QuicMigrationAttemptContext, like other migration attempts causes.
  if (cause_ == QuicMigrationAttemptCause::kMultiPortPath) {
    return;
  }

  using quic_session_state::AttemptKind;
  if (attempt_->attempt_result().kind == AttemptKind::Unknown &&
      !is_session_alive_.Run()) {
    attempt_->set_result(
        AttemptKind::Ineligible,
        static_cast<int>(
            QuicMigrationAttemptIneligibleReason::kSessionDestroyed),
        0);
  }

  const auto outcome = attempt_->attempt_result();
  const std::string_view trigger_str =
      QuicMigrationAttemptCauseToString(cause_);
  switch (outcome.kind) {
    case AttemptKind::Success:
      base::UmaHistogramBoolean("Net.Quic.Migration.Attempt.Eligible", true);
      base::UmaHistogramBoolean(
          base::StrCat(
              {"Net.Quic.Migration.Attempt.Eligible.ByTrigger.", trigger_str}),
          true);
      break;
    case AttemptKind::Failure:
    case AttemptKind::SocketFailure: {
      base::UmaHistogramBoolean("Net.Quic.Migration.Attempt.Eligible", false);
      base::UmaHistogramBoolean(
          base::StrCat(
              {"Net.Quic.Migration.Attempt.Eligible.ByTrigger.", trigger_str}),
          false);
      QuicMigrationAttemptFailureReason failure_reason;
      if (outcome.kind == AttemptKind::SocketFailure) {
        const auto step = static_cast<QuicSocketConfigStep>(outcome.reason);
        // General failure reason logging.
        failure_reason = QuicMigrationAttemptFailureReason::kSocketConfigFailed;

        // Detailed, socket specific, failure logging.
        base::UmaHistogramEnumeration(
            "Net.Quic.Migration.Attempt.SocketConfigError.Step", step);
        base::UmaHistogramEnumeration(
            base::StrCat({"Net.Quic.Migration.Attempt.SocketConfigError.Step."
                          "ByTrigger.",
                          trigger_str}),
            step);
        base::UmaHistogramSparse(
            "Net.Quic.Migration.Attempt.SocketConfigError.NetError",
            -outcome.net_error);
        base::UmaHistogramSparse(
            base::StrCat({"Net.Quic.Migration.Attempt.SocketConfigError."
                          "NetError.ByStep.",
                          QuicSocketConfigStepToString(step)}),
            -outcome.net_error);
        base::UmaHistogramSparse(
            base::StrCat({"Net.Quic.Migration.Attempt.SocketConfigError."
                          "NetError.ByTrigger.",
                          trigger_str}),
            -outcome.net_error);
      } else {
        failure_reason =
            static_cast<QuicMigrationAttemptFailureReason>(outcome.reason);
      }

      base::UmaHistogramEnumeration("Net.Quic.Migration.Attempt.FailureReason",
                                    failure_reason);
      base::UmaHistogramEnumeration(
          base::StrCat({"Net.Quic.Migration.Attempt.FailureReason.ByTrigger.",
                        trigger_str}),
          failure_reason);
      if (is_google_host_) {
        base::UmaHistogramEnumeration(
            "Net.Quic.Migration.Attempt.FailureReason.GoogleHost",
            failure_reason);
        base::UmaHistogramEnumeration(
            base::StrCat({"Net.Quic.Migration.Attempt.FailureReason.ByTrigger.",
                          trigger_str, ".GoogleHost"}),
            failure_reason);
      }
      break;
    }
    case Outcome::kIneligible:
      RecordIneligible(cause_, std::get<QuicMigrationAttemptIneligibleReason>(
                                   outcome_details_));
      break;
    case Outcome::kSuperseded:
      RecordSuperseded(cause_,
                       std::get<QuicMigrationAttemptCause>(outcome_details_));
      break;
    case Outcome::kUnknown:
      base::UmaHistogramBoolean(
          "Net.Quic.Migration.Attempt.UnclassifiedOutcome", true);
      break;
  }
}

namespace {

bool RecordSpuriousOutcome(bool accepted) {
  if (!accepted) {
    // TODO(crbug.com/557126867): Replace this UMA with a CHECK once duplicate
    // outcomes have been ruled out.
    base::UmaHistogramBoolean("Net.Quic.Migration.Attempt.SpuriousOutcome",
                              true);
  }
  return accepted;
}

}  // namespace

void QuicMigrationAttemptContext::SetSuccess() {
  RecordSpuriousOutcome(
      attempt_->set_result(quic_session_state::AttemptKind::Success, 0, 0));
}

void QuicMigrationAttemptContext::SetFailure(
    QuicMigrationAttemptFailureReason reason) {
  CHECK_NE(reason, QuicMigrationAttemptFailureReason::kSocketConfigFailed);
  if (RecordSpuriousOutcome(
          attempt_->set_result(quic_session_state::AttemptKind::Failure,
                               static_cast<int>(reason), 0))) {
    failure_reason_ = reason;
  }
}

void QuicMigrationAttemptContext::SetSocketConfigFailure(
    QuicSocketConfigStep step,
    int net_error) {
  CHECK_LT(net_error, 0);
  if (RecordSpuriousOutcome(
          attempt_->set_result(quic_session_state::AttemptKind::SocketFailure,
                               static_cast<int>(step), net_error))) {
    socket_failure_ = SocketConfigFailureDetails{step, net_error};
  }
}

void QuicMigrationAttemptContext::SetIneligible(
    QuicMigrationAttemptIneligibleReason reason) {
  RecordSpuriousOutcome(
      attempt_->set_result(quic_session_state::AttemptKind::Ineligible,
                           static_cast<int>(reason), 0));
}

void QuicMigrationAttemptContext::SetSuperseded(
    QuicMigrationAttemptCause cause) {
  RecordSpuriousOutcome(attempt_->set_result(
      quic_session_state::AttemptKind::Superseded, static_cast<int>(cause), 0));
}

}  // namespace net
