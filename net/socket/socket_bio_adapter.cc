// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/socket/socket_bio_adapter.h"

#include <stdio.h>
#include <string.h>

#include <algorithm>

#include "base/check_op.h"
#include "base/containers/span.h"
#include "base/debug/alias.h"
#include "base/functional/bind.h"
#include "base/location.h"
#include "base/notimplemented.h"
#include "base/notreached.h"
#include "base/numerics/safe_conversions.h"
#include "base/task/single_thread_task_runner.h"
#include "net/base/io_buffer.h"
#include "net/base/net_errors.h"
#include "net/socket/socket.h"
#include "net/socket/socket_bio.rs.h"
#include "net/socket/stream_socket.h"
#include "net/ssl/openssl_ssl_util.h"
#include "net/traffic_annotation/network_traffic_annotation.h"
#include "third_party/boringssl/src/include/openssl/bio.h"

namespace {

const net::NetworkTrafficAnnotationTag kTrafficAnnotation =
    net::DefineNetworkTrafficAnnotation("socket_bio_adapter", R"(
      semantics {
        sender: "Socket BIO Adapter"
        description:
          "SocketBIOAdapter is used only internal to //net code as an internal "
          "detail to implement a TLS connection for a Socket class, and is not "
          "being called directly outside of this abstraction."
        trigger:
          "Establishing a TLS connection to a remote endpoint. There are many "
          "different ways in which a TLS connection may be triggered, such as "
          "loading an HTTPS URL."
        data:
          "All data sent or received over a TLS connection. This traffic may "
          "either be the handshake or application data. During the handshake, "
          "the target host name, user's IP, data related to previous "
          "handshake, client certificates, and channel ID, may be sent. When "
          "the connection is used to load an HTTPS URL, the application data "
          "includes cookies, request headers, and the response body."
        destination: OTHER
        destination_other:
          "Any destination the implementing socket is connected to."
      }
      policy {
        cookies_allowed: NO
        setting: "This feature cannot be disabled."
        policy_exception_justification: "Essential for navigation."
      })");

}  // namespace

namespace net {

SocketBIOAdapter::SocketBIOAdapter(StreamSocket* socket,
                                   int read_buffer_capacity,
                                   int write_buffer_capacity,
                                   Delegate* delegate)
    : socket_(socket),
      read_buffer_capacity_(read_buffer_capacity),
      write_buffer_capacity_(write_buffer_capacity),
      duplex_(socket_bio::new_duplex(write_buffer_capacity)),
      delegate_(delegate) {
  bio_.reset(BIO_new(BIOMethod()));
  BIO_set_data(bio_.get(), this);
  BIO_set_init(bio_.get(), 1);

  read_callback_ = base::BindRepeating(&SocketBIOAdapter::OnSocketReadComplete,
                                       weak_factory_.GetWeakPtr());
  write_callback_ = base::BindRepeating(
      &SocketBIOAdapter::OnSocketWriteComplete, weak_factory_.GetWeakPtr());
}

SocketBIOAdapter::~SocketBIOAdapter() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  // BIOs are reference-counted and may outlive the adapter. Clear the pointer
  // so future operations fail.
  BIO_set_data(bio_.get(), nullptr);
}

bool SocketBIOAdapter::HasPendingReadData() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  return duplex_->read_buffered();
}

size_t SocketBIOAdapter::GetAllocationSize() const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  size_t buffer_size = 0;
  if (read_buffer_)
    buffer_size += read_buffer_capacity_;

  if (write_buffer_)
    buffer_size += write_buffer_capacity_;
  return buffer_size;
}

int SocketBIOAdapter::BIORead(base::span<uint8_t> out) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  if (out.empty()) {
    return 0;
  }
  using socket_bio::ReadKind;
  for (;;) {
    const auto plan = duplex_->next_read(out.size());
    switch (plan.kind) {
      case ReadKind::Start: {
        CHECK(!read_buffer_);
        read_buffer_ =
            base::MakeRefCounted<IOBufferWithSize>(read_buffer_capacity_);
        int result = socket_->ReadIfReady(
            read_buffer_.get(), read_buffer_capacity_,
            base::BindOnce(&SocketBIOAdapter::OnSocketReadIfReadyComplete,
                           weak_factory_.GetWeakPtr()));
        if (result == ERR_IO_PENDING) {
          // A readiness wait takes no ownership of the supplied buffer.
          read_buffer_ = nullptr;
        } else if (result == ERR_READ_IF_READY_NOT_IMPLEMENTED) {
          result = socket_->Read(read_buffer_.get(), read_buffer_capacity_,
                                 read_callback_);
        }
        if (result != ERR_IO_PENDING) {
          HandleSocketReadResult(result);
        }
        break;
      }
      case ReadKind::Wait:
        BIO_set_retry_read(bio());
        return -1;
      case ReadKind::Error:
        OpenSSLPutNetError(FROM_HERE, plan.result);
        return -1;
      case ReadKind::Copy:
        out.copy_prefix_from(read_buffer_->span().subspan(
            plan.offset, static_cast<size_t>(plan.result)));
        if (plan.release) {
          read_buffer_ = nullptr;
        }
        return plan.result;
    }
  }
}

void SocketBIOAdapter::HandleSocketReadResult(int result) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  duplex_->read_result(result, false);
  if (!duplex_->read_buffered()) {
    read_buffer_ = nullptr;
  }
}

void SocketBIOAdapter::OnSocketReadComplete(int result) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  HandleSocketReadResult(result);
  delegate_->OnReadReady();
}

void SocketBIOAdapter::OnSocketReadIfReadyComplete(int result) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  duplex_->read_result(result, true);
  delegate_->OnReadReady();
}

int SocketBIOAdapter::BIOWrite(base::span<const uint8_t> in) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  if (in.empty()) {
    return 0;
  }
  const auto plan = duplex_->append(in.size());
  if (plan.result == ERR_IO_PENDING) {
    BIO_set_retry_write(bio());
    return -1;
  }
  if (plan.result < 0) {
    OpenSSLPutNetError(FROM_HERE, plan.result);
    return -1;
  }
  if (!write_buffer_) {
    write_buffer_ = base::MakeRefCounted<GrowableIOBuffer>();
    write_buffer_->SetCapacity(write_buffer_capacity_);
  }
  // The write in flight can refer to an earlier part of this allocation.
  auto ring = write_buffer_->everything();
  ring.subspan(plan.offset, plan.first).copy_from(in.take_first(plan.first));
  if (plan.second) {
    ring.first(plan.second).copy_from(in.first(plan.second));
  }
  SocketWrite();
  if (duplex_->signal_read_error()) {
    base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
        FROM_HERE, base::BindOnce(&SocketBIOAdapter::CallOnReadReady,
                                  weak_factory_.GetWeakPtr()));
  }
  return plan.result;
}

void SocketBIOAdapter::SocketWrite() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  while (const int size = duplex_->begin_write()) {
    const int result = socket_->Write(write_buffer_.get(), size,
                                      write_callback_, kTrafficAnnotation);
    if (result == ERR_IO_PENDING) {
      return;
    }
    HandleSocketWriteResult(result);
  }
}

bool SocketBIOAdapter::HandleSocketWriteResult(int result) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  const auto update = duplex_->write_result(result);
  if (update.empty) {
    write_buffer_ = nullptr;
  } else {
    write_buffer_->set_offset(update.offset);
  }
  return update.full;
}

void SocketBIOAdapter::OnSocketWriteComplete(int result) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  const bool was_full = HandleSocketWriteResult(result);
  SocketWrite();
  if (was_full) {
    base::WeakPtr<SocketBIOAdapter> guard(weak_factory_.GetWeakPtr());
    delegate_->OnWriteReady();
    if (!guard) {
      return;
    }
  }
  if (result < 0 && duplex_->read_pending()) {
    delegate_->OnReadReady();
  }
}

void SocketBIOAdapter::CallOnReadReady() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  if (duplex_->read_pending()) {
    delegate_->OnReadReady();
  }
}

SocketBIOAdapter* SocketBIOAdapter::GetAdapter(BIO* bio) {
  SocketBIOAdapter* adapter =
      reinterpret_cast<SocketBIOAdapter*>(BIO_get_data(bio));
  if (adapter) {
    CHECK_EQ(bio, adapter->bio());
  }
  return adapter;
}

UNSAFE_BUFFER_USAGE
int SocketBIOAdapter::BIOWriteWrapper(BIO* bio, const char* in, int len) {
  BIO_clear_retry_flags(bio);

  SocketBIOAdapter* adapter = GetAdapter(bio);
  if (!adapter) {
    OpenSSLPutNetError(FROM_HERE, ERR_UNEXPECTED);
    return -1;
  }

  // SAFETY: BoringSSL calls this method with a valid pointer `in` and
  // corresponding length `len`.
  return adapter->BIOWrite(base::as_bytes(
      UNSAFE_BUFFERS(base::span(in, base::checked_cast<size_t>(len)))));
}

UNSAFE_BUFFER_USAGE
int SocketBIOAdapter::BIOReadWrapper(BIO* bio, char* out, int len) {
  BIO_clear_retry_flags(bio);

  SocketBIOAdapter* adapter = GetAdapter(bio);
  if (!adapter) {
    OpenSSLPutNetError(FROM_HERE, ERR_UNEXPECTED);
    return -1;
  }

  // SAFETY: BoringSSL calls this method with a valid pointer `out` and
  // corresponding length `len`.
  return adapter->BIORead(base::as_writable_bytes(
      UNSAFE_BUFFERS(base::span(out, base::checked_cast<size_t>(len)))));
}

long SocketBIOAdapter::BIOCtrlWrapper(BIO* bio,
                                      int cmd,
                                      long larg,
                                      void* parg) {
  switch (cmd) {
    case BIO_CTRL_FLUSH:
      // The SSL stack requires BIOs handle BIO_flush.
      return 1;
  }

  NOTIMPLEMENTED();
  return 0;
}

const BIO_METHOD* SocketBIOAdapter::BIOMethod() {
  static const BIO_METHOD* kMethod = []() {
    BIO_METHOD* method = BIO_meth_new(0, nullptr);
    CHECK(method);
    CHECK(BIO_meth_set_write(method, SocketBIOAdapter::BIOWriteWrapper));
    CHECK(BIO_meth_set_read(method, SocketBIOAdapter::BIOReadWrapper));
    CHECK(BIO_meth_set_ctrl(method, SocketBIOAdapter::BIOCtrlWrapper));
    return method;
  }();
  return kMethod;
}

}  // namespace net
