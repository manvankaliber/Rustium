// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/proxy_resolution/pac_file_decider.h"

#include <utility>

#include "base/check_op.h"
#include "base/containers/span_rust.h"
#include "base/functional/bind.h"
#include "base/functional/callback_helpers.h"
#include "base/notreached.h"
#include "base/time/time.h"
#include "base/values.h"
#include "net/base/completion_repeating_callback.h"
#include "net/base/host_port_pair.h"
#include "net/base/isolation_info.h"
#include "net/base/net_errors.h"
#include "net/base/request_priority.h"
#include "net/log/net_log_capture_mode.h"
#include "net/log/net_log_event_type.h"
#include "net/log/net_log_source_type.h"
#include "net/proxy_resolution/dhcp_pac_file_fetcher.h"
#include "net/proxy_resolution/pac_decider.rs.h"
#include "net/proxy_resolution/pac_file_fetcher.h"
#include "net/url_request/url_request_context.h"

namespace net {

namespace {

using pac_decider::Decision;
using pac_decider::Source;
using pac_decider::Step;

// This is the hard-coded location used by the DNS portion of web proxy
// auto-discovery.
//
// Note that we not use DNS devolution to find the WPAD host, since that could
// be dangerous should our top level domain registry  become out of date.
//
// Instead we directly resolve "wpad", and let the operating system apply the
// DNS suffix search paths. This is the same approach taken by Firefox, and
// compatibility hasn't been an issue.
//
// For more details, also check out this comment:
// http://code.google.com/p/chromium/issues/detail?id=18575#c20
const char kWpadUrl[] = "http://wpad/wpad.dat";
const int kQuickCheckDelayMs = 1000;

base::DictValue PacSourceNetLogParams(Source type,
                                      const GURL& effective_pac_url) {
  base::DictValue dict;
  std::string source;
  switch (type) {
    case Source::WpadDhcp:
      source = "WPAD DHCP";
      break;
    case Source::WpadDns:
      source = "WPAD DNS: ";
      source += effective_pac_url.possibly_invalid_spec();
      break;
    case Source::Custom:
      source = "Custom PAC URL: ";
      source += effective_pac_url.possibly_invalid_spec();
      break;
    case Source::None:
      NOTREACHED();
  }
  dict.Set("source", source);
  return dict;
}

}  // namespace

PacFileDataWithSource::PacFileDataWithSource() = default;
PacFileDataWithSource::~PacFileDataWithSource() = default;
PacFileDataWithSource::PacFileDataWithSource(const PacFileDataWithSource&) =
    default;
PacFileDataWithSource& PacFileDataWithSource::operator=(
    const PacFileDataWithSource&) = default;

PacFileDecider::PacFileDecider(PacFileFetcher* pac_file_fetcher,
                               DhcpPacFileFetcher* dhcp_pac_file_fetcher,
                               NetLog* net_log)
    : pac_file_fetcher_(pac_file_fetcher),
      dhcp_pac_file_fetcher_(dhcp_pac_file_fetcher),
      pending_operation_(Step::Idle),
      net_log_(NetLogWithSource::Make(net_log,
                                      NetLogSourceType::PAC_FILE_DECIDER)) {}

PacFileDecider::~PacFileDecider() {
  if (pending_operation_ != Step::Idle) {
    Cancel();
  }
}

int PacFileDecider::Start(const ProxyConfigWithAnnotation& config,
                          const base::TimeDelta wait_delay,
                          bool fetch_pac_bytes,
                          CompletionOnceCallback callback) {
  DCHECK_EQ(Step::Idle, pending_operation_);
  DCHECK(!callback.is_null());

  net_log_.BeginEvent(NetLogEventType::PAC_FILE_DECIDER);

  fetch_pac_bytes_ = fetch_pac_bytes;

  // Save the |wait_delay| as a non-negative value.
  wait_delay_ = wait_delay;
  if (wait_delay_.is_negative()) {
    wait_delay_ = base::TimeDelta();
  }

  pac_mandatory_ = config.value().pac_mandatory();
  current_pac_source_index_ = 0;
  auto_detect_ = config.value().auto_detect();
  custom_pac_url_ =
      config.value().has_pac_url() ? config.value().pac_url() : GURL();
  proxy_override_rules_ = config.value().proxy_override_rules();

  Decision decision = GetDecision(Step::Idle, OK);
  if (decision.step == Step::RejectScript) {
    DidComplete();
    return ERR_PAC_SCRIPT_FAILED;
  }

  traffic_annotation_ =
      net::MutableNetworkTrafficAnnotationTag(config.traffic_annotation());
  int rv = DoLoop(decision, OK);
  if (rv == ERR_IO_PENDING) {
    callback_ = std::move(callback);
  } else {
    DidComplete();
  }

  return rv;
}

void PacFileDecider::OnShutdown() {
  // Don't do anything if idle.
  if (pending_operation_ == Step::Idle) {
    return;
  }

  // Just cancel any pending work.
  Cancel();
}

const ProxyConfigWithAnnotation& PacFileDecider::effective_config() const {
  DCHECK_EQ(Step::Idle, pending_operation_);
  return effective_config_;
}

const PacFileDataWithSource& PacFileDecider::script_data() const {
  DCHECK_EQ(Step::Idle, pending_operation_);
  return script_data_;
}

void PacFileDecider::OnIOCompletion(int result) {
  DCHECK_NE(Step::Idle, pending_operation_);
  Decision decision = CompleteOperation(result);
  int rv = DoLoop(decision, result);
  if (rv != ERR_IO_PENDING) {
    DidComplete();
    std::move(callback_).Run(rv);
  }
}

int PacFileDecider::DoLoop(Decision decision, int result) {
  for (;;) {
    switch (decision.step) {
      case Step::Wait:
        result = DoWait();
        break;
      case Step::QuickCheck:
        result = DoQuickCheck();
        break;
      case Step::Fetch:
        result = DoFetchPacScript(decision.source);
        break;
      case Step::Fallback:
        ++current_pac_source_index_;
        net_log_.AddEvent(
            NetLogEventType::PAC_FILE_DECIDER_FALLING_BACK_TO_NEXT_PAC_SOURCE);
        decision = GetDecision(Step::Fallback, OK);
        continue;
      case Step::UseFetched:
      case Step::UseCustomUrl:
      case Step::UseAutoDetect:
        AcceptScript(decision);
        return OK;
      case Step::ReturnError:
        return result;
      case Step::RejectScript:
        return ERR_PAC_SCRIPT_FAILED;
      case Step::Idle:
        NOTREACHED();
    }

    if (result == ERR_IO_PENDING) {
      return result;
    }
    decision = CompleteOperation(result);
  }
}

Decision PacFileDecider::GetDecision(Step completed, int result) const {
  rust::Slice<const uint8_t> script;
  if (completed == Step::Fetch && result == OK) {
    script = base::SpanToRustSlice(base::as_byte_span(pac_script_));
  }

  return pac_decider::decide(completed, current_pac_source_index_,
                             pac_decider::DecisionInput{
                                 .auto_detect = auto_detect_,
                                 .has_custom_url = custom_pac_url_.is_valid(),
                                 .fetch_bytes = fetch_pac_bytes_,
                                 .quick_check_enabled = quick_check_enabled_,
                                 .succeeded = result == OK,
                             },
                             script);
}

Decision PacFileDecider::CompleteOperation(int result) {
  Step completed = std::exchange(pending_operation_, Step::Idle);
  switch (completed) {
    case Step::Wait:
      DCHECK_EQ(OK, result);
      if (wait_delay_.ToInternalValue() != 0) {
        net_log_.EndEventWithNetErrorCode(
            NetLogEventType::PAC_FILE_DECIDER_WAIT, result);
      }
      break;
    case Step::QuickCheck:
      DCHECK(quick_check_enabled_);
      // A quick check without a resolver completes without starting a timer.
      if (resolve_request_) {
        resolve_request_.reset();
        quick_check_timer_.Stop();
      }
      DCHECK_LE(result, OK);
      break;
    case Step::Fetch:
      DCHECK(fetch_pac_bytes_);
      net_log_.EndEventWithNetErrorCode(
          NetLogEventType::PAC_FILE_DECIDER_FETCH_PAC_SCRIPT, result);
      DCHECK_LE(result, OK);
      break;
    default:
      NOTREACHED();
  }
  return GetDecision(completed, result);
}

int PacFileDecider::DoWait() {
  pending_operation_ = Step::Wait;

  // If no waiting is required, continue on to the next state.
  if (wait_delay_.ToInternalValue() == 0) {
    return OK;
  }

  // Otherwise wait the specified amount of time.
  wait_timer_.Start(FROM_HERE, wait_delay_, this,
                    &PacFileDecider::OnWaitTimerFired);
  net_log_.BeginEvent(NetLogEventType::PAC_FILE_DECIDER_WAIT);
  return ERR_IO_PENDING;
}

int PacFileDecider::DoQuickCheck() {
  DCHECK(quick_check_enabled_);
  if (!pac_file_fetcher_ || !pac_file_fetcher_->GetRequestContext() ||
      !pac_file_fetcher_->GetRequestContext()->host_resolver()) {
    // If we have no resolver, skip QuickCheck altogether.
    pending_operation_ = Step::QuickCheck;
    return OK;
  }

  std::string host = GURL(kWpadUrl).GetHost();

  HostResolver::ResolveHostParameters parameters;
  // We use HIGHEST here because proxy decision blocks doing any other requests.
  parameters.initial_priority = HIGHEST;
  // Only resolve via the system resolver for maximum compatibility with DNS
  // suffix search paths, because for security, we are relying on suffix search
  // paths rather than WPAD-standard DNS devolution.
  parameters.source = HostResolverSource::SYSTEM;

  // For most users, the WPAD DNS query will have no results. Allowing the query
  // to go out via LLMNR or mDNS (which usually have no quick negative response)
  // would therefore typically result in waiting the full timeout before
  // `quick_check_timer_` fires. Given that a lot of Chrome requests could be
  // blocked on completing these checks, it is better to avoid multicast
  // resolution for WPAD.
  // See crbug.com/1176970.
  parameters.avoid_multicast_resolution = true;

  HostResolver* host_resolver =
      pac_file_fetcher_->GetRequestContext()->host_resolver();
  resolve_request_ = host_resolver->CreateRequest(
      HostPortPair(std::move(host), 80),
      pac_file_fetcher_->isolation_info().network_anonymization_key(),
      // TODO(crbug.com/516746450): Support targeting a network when fetching
      // PAC files.
      handles::kInvalidNetworkHandle, net_log_, parameters);

  CompletionRepeatingCallback callback = base::BindRepeating(
      &PacFileDecider::OnIOCompletion, base::Unretained(this));

  pending_operation_ = Step::QuickCheck;
  quick_check_timer_.Start(FROM_HERE, base::Milliseconds(kQuickCheckDelayMs),
                           base::BindOnce(callback, ERR_NAME_NOT_RESOLVED));

  return resolve_request_->Start(callback);
}

int PacFileDecider::DoFetchPacScript(Source source) {
  DCHECK(fetch_pac_bytes_);

  pending_operation_ = Step::Fetch;
  GURL effective_pac_url = PacUrl(source);

  net_log_.BeginEvent(NetLogEventType::PAC_FILE_DECIDER_FETCH_PAC_SCRIPT, [&] {
    return PacSourceNetLogParams(source, effective_pac_url);
  });

  if (source == Source::WpadDhcp) {
    if (!dhcp_pac_file_fetcher_) {
      net_log_.AddEvent(NetLogEventType::PAC_FILE_DECIDER_HAS_NO_FETCHER);
      return ERR_UNEXPECTED;
    }

    return dhcp_pac_file_fetcher_->Fetch(
        &pac_script_,
        base::BindOnce(&PacFileDecider::OnIOCompletion, base::Unretained(this)),
        net_log_, NetworkTrafficAnnotationTag(traffic_annotation_));
  }

  if (!pac_file_fetcher_) {
    net_log_.AddEvent(NetLogEventType::PAC_FILE_DECIDER_HAS_NO_FETCHER);
    return ERR_UNEXPECTED;
  }

  return pac_file_fetcher_->Fetch(
      effective_pac_url, &pac_script_,
      base::BindOnce(&PacFileDecider::OnIOCompletion, base::Unretained(this)),
      NetworkTrafficAnnotationTag(traffic_annotation_));
}

void PacFileDecider::AcceptScript(const Decision& decision) {
  script_data_.from_auto_detect = decision.source != Source::Custom;

  ProxyConfig config;
  switch (decision.step) {
    case Step::UseFetched: {
      script_data_.data = PacFileData::FromUTF16(pac_script_);
      GURL pac_url = decision.source == Source::WpadDhcp
                         ? dhcp_pac_file_fetcher_->GetPacURL()
                         : PacUrl(decision.source);
      config = ProxyConfig::CreateFromCustomPacURL(pac_url);
      break;
    }
    case Step::UseCustomUrl:
      script_data_.data = PacFileData::FromURL(custom_pac_url_);
      config = ProxyConfig::CreateFromCustomPacURL(custom_pac_url_);
      break;
    case Step::UseAutoDetect:
      script_data_.data = PacFileData::ForAutoDetect();
      config = ProxyConfig::CreateAutoDetect();
      break;
    default:
      NOTREACHED();
  }

  if (!script_data_.from_auto_detect) {
    config.set_pac_mandatory(pac_mandatory_);
  }
  config.set_proxy_override_rules(proxy_override_rules_);

  effective_config_ = ProxyConfigWithAnnotation(
      config, net::NetworkTrafficAnnotationTag(traffic_annotation_));
}

GURL PacFileDecider::PacUrl(Source source) const {
  switch (source) {
    case Source::WpadDhcp:
      return GURL();
    case Source::WpadDns:
      return GURL(kWpadUrl);
    case Source::Custom:
      return custom_pac_url_;
    case Source::None:
      break;
  }
  NOTREACHED();
}

void PacFileDecider::OnWaitTimerFired() {
  OnIOCompletion(OK);
}

void PacFileDecider::DidComplete() {
  net_log_.EndEvent(NetLogEventType::PAC_FILE_DECIDER);
}

void PacFileDecider::Cancel() {
  DCHECK_NE(Step::Idle, pending_operation_);

  net_log_.AddEvent(NetLogEventType::CANCELLED);

  switch (pending_operation_) {
    case Step::QuickCheck:
      quick_check_timer_.Stop();
      resolve_request_.reset();
      break;
    case Step::Wait:
      wait_timer_.Stop();
      break;
    case Step::Fetch:
      // A DHCP fetch can run without a URL fetcher.
      if (pac_file_fetcher_) {
        pac_file_fetcher_->Cancel();
      }
      break;
    default:
      break;
  }

  pending_operation_ = Step::Idle;

  // This is safe to call in any state.
  if (dhcp_pac_file_fetcher_) {
    dhcp_pac_file_fetcher_->Cancel();
  }

  DCHECK(!resolve_request_);

  DidComplete();
}

}  // namespace net
