// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/dns_http_attempt.h"

#include <stdint.h>

#include <optional>
#include <string>

#include "base/base64url.h"
#include "base/byte_size.h"
#include "base/containers/span_rust.h"
#include "base/memory/weak_ptr.h"
#include "base/no_destructor.h"
#include "base/task/sequenced_task_runner.h"
#include "base/task/single_thread_task_runner.h"
#include "base/time/time.h"
#include "base/values.h"
#include "net/base/completion_once_callback.h"
#include "net/base/elements_upload_data_stream.h"
#include "net/base/io_buffer.h"
#include "net/base/isolation_info.h"
#include "net/base/net_errors.h"
#include "net/base/network_isolation_partition.h"
#include "net/base/request_priority.h"
#include "net/base/upload_bytes_element_reader.h"
#include "net/dns/dns_names_util.h"
#include "net/dns/dns_network_doh.rs.h"
#include "net/dns/dns_query.h"
#include "net/dns/dns_response.h"
#include "net/dns/host_resolver.h"
#include "net/dns/public/dns_protocol.h"
#include "net/dns/public/resolution_details.h"
#include "net/dns/resolve_context.h"
#include "net/log/net_log_capture_mode.h"
#include "net/log/net_log_values.h"
#include "net/log/net_log_with_source.h"
#include "net/third_party/uri_template/uri_template.h"
#include "net/traffic_annotation/network_traffic_annotation.h"
#include "net/url_request/url_request.h"
#include "net/url_request/url_request_context.h"
#include "third_party/abseil-cpp/absl/container/flat_hash_map.h"
#include "url/gurl.h"

namespace net {

namespace {

const char kDnsOverHttpResponseContentType[] = "application/dns-message";

}  // namespace

// static
const IsolationInfo& DnsHTTPAttempt::GetDohIsolationInfo() {
  static const base::NoDestructor<IsolationInfo> kIsolationInfo(
      IsolationInfo::CreateEmptyWithPartition(
          NetworkIsolationPartition::kDnsOverHttps));
  return *kIsolationInfo;
}

DnsHTTPAttempt::DnsHTTPAttempt(base::WeakPtr<ResolveContext> resolve_context,
                               DnsSession* session,
                               size_t doh_server_index,
                               std::unique_ptr<DnsQuery> query,
                               const std::string& server_template,
                               const GURL& gurl_without_parameters,
                               bool use_post,
                               URLRequestContext* url_request_context,
                               RequestPriority request_priority,
                               bool is_probe)
    : DnsAttempt(doh_server_index),
      is_probe_(is_probe),
      request_priority_(request_priority),
      body_(dns_doh_body::new_body()),
      query_(std::move(query)),
      net_log_(NetLogWithSource::Make(NetLog::Get(),
                                      NetLogSourceType::DNS_OVER_HTTPS)) {
  if (!is_probe) {
    resolve_context_ = std::move(resolve_context);
    session_ = session;
  }

  GURL url;
  if (use_post) {
    // Set url for a POST request
    url = gurl_without_parameters;
  } else {
    // Set url for a GET request
    std::string url_string;
    absl::flat_hash_map<std::string, std::string> parameters;
    std::string encoded_query;
    base::Base64UrlEncode(std::string_view(query_->io_buffer()->data(),
                                           query_->io_buffer()->size()),
                          base::Base64UrlEncodePolicy::OMIT_PADDING,
                          &encoded_query);
    parameters.emplace("dns", encoded_query);
    uri_template::Expand(server_template, parameters, &url_string);
    url = GURL(url_string);
  }

  net_log_.BeginEvent(NetLogEventType::DOH_URL_REQUEST, [&] {
    if (is_probe) {
      return NetLogStartParams("(probe)", query_->qtype());
    }
    std::optional<std::string> hostname =
        dns_names_util::NetworkToDottedName(query_->qname());
    DCHECK(hostname.has_value());
    return NetLogStartParams(*hostname, query_->qtype());
  });

  HttpRequestHeaders extra_request_headers;
  extra_request_headers.SetHeader(HttpRequestHeaders::kAccept,
                                  kDnsOverHttpResponseContentType);
  // Send minimal request headers where possible.
  extra_request_headers.SetHeader(HttpRequestHeaders::kAcceptLanguage, "*");
  extra_request_headers.SetHeader(HttpRequestHeaders::kUserAgent, "Chrome");
  extra_request_headers.SetHeader(HttpRequestHeaders::kAcceptEncoding,
                                  "identity");

  DCHECK(url_request_context);
  request_ = url_request_context->CreateRequest(
      url, request_priority_, this,
      net::DefineNetworkTrafficAnnotation("dns_over_https", R"(
      semantics {
        sender: "DNS over HTTPS"
        description: "Domain name resolution over HTTPS"
        trigger: "User enters a navigates to a domain or Chrome otherwise "
                  "makes a connection to a domain whose IP address isn't cached"
        data: "The domain name that is being requested"
        destination: OTHER
        destination_other: "The user configured DNS over HTTPS server, which"
                            "may be dns.google.com"
        last_reviewed: "2026-02-17"
        internal {
          contacts {
            owners: "//net/dns/OWNERS"
          }
          contacts {
            owners: "//net/OWNERS"
          }
        }
        user_data {
          type: SENSITIVE_URL
        }
      }
      policy {
        cookies_allowed: NO
        setting:
          "You can configure this feature via that 'dns_over_https_servers' and"
          "'dns_over_https.method' prefs. Empty lists imply this feature is"
          "disabled"
        policy_exception_justification: "Experimental feature that"
                                        "is disabled by default"
      }
    )"),
      handles::kInvalidNetworkHandle, /*is_for_websockets=*/false,
      net_log_.source());

  if (use_post) {
    request_->set_method("POST");
    request_->SetIdempotency(IDEMPOTENT);
    std::unique_ptr<UploadElementReader> reader =
        std::make_unique<UploadBytesElementReader>(query_->io_buffer()->span());
    request_->set_upload(
        ElementsUploadDataStream::CreateWithReader(std::move(reader)));
    extra_request_headers.SetHeader(HttpRequestHeaders::kContentType,
                                    kDnsOverHttpResponseContentType);
  }

  request_->SetExtraRequestHeaders(extra_request_headers);
  // Apply special policy to DNS lookups for for a DoH server hostname to
  // avoid deadlock and enable the use of preconfigured IP addresses.
  request_->SetSecureDnsPolicy(SecureDnsPolicy::kBootstrap);
  request_->SetLoadFlags(request_->load_flags() | LOAD_DISABLE_CACHE |
                         LOAD_BYPASS_PROXY);
  request_->set_disallow_credentials();
  request_->set_isolation_info(GetDohIsolationInfo());
}

DnsHTTPAttempt::~DnsHTTPAttempt() = default;

int DnsHTTPAttempt::Start(CompletionOnceCallback callback) {
  start_time_ = base::TimeTicks::Now();
  callback_ = std::move(callback);
  // Start the request asynchronously to avoid reentrancy in
  // the network stack.
  HostResolver::GetTaskRunner(request_priority_)
      ->PostTask(FROM_HERE, base::BindOnce(&DnsHTTPAttempt::StartAsync,
                                           weak_factory_.GetWeakPtr()));
  return ERR_IO_PENDING;
}

const DnsQuery* DnsHTTPAttempt::GetQuery() const {
  return query_.get();
}

const DnsResponse* DnsHTTPAttempt::GetResponse() const {
  const DnsResponse* resp = response_.get();
  return (resp != nullptr && resp->IsValid()) ? resp : nullptr;
}

base::Value DnsHTTPAttempt::GetRawResponseBufferForLog() const {
  if (!response_) {
    return base::Value();
  }

  return NetLogBinaryValue(response_->io_buffer()->data(),
                           response_->io_buffer_size());
}

const NetLogWithSource& DnsHTTPAttempt::GetSocketNetLog() const {
  return net_log_;
}

void DnsHTTPAttempt::OnResponseStarted(net::URLRequest* request,
                                       int net_error) {
  DCHECK_NE(ERR_IO_PENDING, net_error);
  int status = 0;
  std::string content_type;
  std::optional<base::ByteSize> content_length;
  if (net_error == OK) {
    status = request_->GetResponseCode();
    if (status == 200 &&
        request->response_headers()->GetMimeType(&content_type)) {
      content_length = request_->response_headers()->GetContentLength();
    }
  }
  const auto plan = body_->headers(
      net_error, net_error != OK && IsHostnameResolutionError(net_error),
      status, base::SpanToRustSlice(base::as_byte_span(content_type)),
      content_length.has_value(),
      content_length ? content_length->InBytes() : 0);
  if (plan.action == dns_doh_body::ReadAction::Finish) {
    ResponseCompleted(plan.error);
    return;
  }
  buffer_ = base::MakeRefCounted<GrowableIOBuffer>();
  const int bytes_read = ReadBody(plan);
  if (bytes_read != ERR_IO_PENDING) {
    OnReadCompleted(request_.get(), bytes_read);
  }
}

void DnsHTTPAttempt::OnReceivedRedirect(URLRequest* request,
                                        const RedirectInfo& redirect_info,
                                        bool* defer_redirect) {
  // Section 5 of RFC 8484 states that scheme must be https.
  if (!redirect_info.new_url.SchemeIs(url::kHttpsScheme)) {
    request->Cancel();
  }
}

void DnsHTTPAttempt::OnReadCompleted(net::URLRequest* request, int bytes_read) {
  const auto plan = body_->body_read(bytes_read);
  using dns_doh_body::ReadAction;
  if (plan.action == ReadAction::Finish) {
    ResponseCompleted(plan.error);
    return;
  }
  if (plan.action == ReadAction::Pending) {
    return;
  }

  const int result = ReadBody(plan);
  if (result == ERR_IO_PENDING) {
    return;
  }
  if (result <= 0) {
    OnReadCompleted(request_.get(), result);
    return;
  }
  // Yield when the provider can supply a series of synchronous reads.
  HostResolver::GetTaskRunner(request_priority_)
      ->PostTask(FROM_HERE, base::BindOnce(&DnsHTTPAttempt::OnReadCompleted,
                                           weak_factory_.GetWeakPtr(),
                                           request_.get(), result));
}

int DnsHTTPAttempt::ReadBody(const dns_doh_body::ReadPlan& plan) {
  if (buffer_->capacity() != plan.capacity) {
    buffer_->SetCapacity(plan.capacity);
  }
  buffer_->set_offset(plan.offset);
  return request_->Read(buffer_.get(), buffer_->RemainingCapacity());
}

bool DnsHTTPAttempt::IsPending() const {
  return !callback_.is_null();
}

void DnsHTTPAttempt::StartAsync() {
  DCHECK(request_);
  request_->Start();
}

void DnsHTTPAttempt::ResponseCompleted(int net_error) {
  DCHECK(request_);
  int rv = CompleteResponse(net_error);

  if (rv == OK &&
      request_->GetLoadTimingInternalInfo().session_source.has_value()) {
    doh_details_ = DohResolutionDetails{
        request_->GetLoadTimingInternalInfo().session_source.value(),
        HttpConnectionInfoToCoarse(request_->response_info().connection_info)};
  }

  // Skip DoH probe requests here since those are most likely to incur the cost
  // of establishing the encrypted tunnel to the DoH server and also don't have
  // an impact on page load time. Also ignore requests that aren't made in
  // automatic secure DNS mode because for this metric we want to measure
  // performance for users with the default setting.
  if (!is_probe_ && resolve_context_ && session_ &&
      session_->config().secure_dns_mode == SecureDnsMode::kAutomatic) {
    resolve_context_->RecordDohSessionStatus(
        server_index(), request_->response_info(),
        request_->GetLoadTimingInternalInfo(),
        base::TimeTicks::Now() - start_time_, rv, session_.get());
  }

  request_.reset();
  session_.reset();
  std::move(callback_).Run(rv);
}

std::optional<DohResolutionDetails> DnsHTTPAttempt::GetDohResolutionDetails()
    const {
  return doh_details_;
}

int DnsHTTPAttempt::CompleteResponse(int net_error) {
  net_log_.EndEventWithNetErrorCode(NetLogEventType::DOH_URL_REQUEST,
                                    net_error);
  DCHECK_NE(net::ERR_IO_PENDING, net_error);
  if (net_error != OK) {
    return net_error;
  }
  if (!buffer_ || body_->body_size() == 0) {
    return ERR_DNS_MALFORMED_RESPONSE;
  }

  const size_t size = body_->body_size();
  buffer_->set_offset(0);
  response_ = std::make_unique<DnsResponse>(buffer_, size);
  if (!response_->InitParse(size, *query_)) {
    return ERR_DNS_MALFORMED_RESPONSE;
  }
  if (response_->rcode() != dns_protocol::kRcodeNOERROR) {
    return FailureRcodeToNetError(response_->rcode());
  }
  return OK;
}

}  // namespace net
