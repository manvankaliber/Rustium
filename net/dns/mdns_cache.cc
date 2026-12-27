// Copyright 2013 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/mdns_cache.h"

#include <stdint.h>

#include <algorithm>
#include <tuple>
#include <utility>

#include "base/check.h"
#include "base/containers/span_rust.h"
#include "base/strings/string_number_conversions.h"
#include "base/strings/string_util.h"
#include "net/dns/dns_network_mdns_cache.rs.h"
#include "net/dns/public/dns_protocol.h"
#include "net/dns/record_parsed.h"
#include "net/dns/record_rdata.h"

// TODO(noamsml): Recursive CNAME closure (backwards and forwards).

namespace net {

namespace {
constexpr size_t kDefaultEntryLimit = 100'000;
}  // namespace

MDnsCache::Key::Key(uint32_t type,
                    const std::string& name,
                    const std::string& optional)
    : type_(type),
      name_lowercase_(base::ToLowerASCII(name)),
      optional_(optional) {}

MDnsCache::Key::Key(const MDnsCache::Key& other) = default;

MDnsCache::Key& MDnsCache::Key::operator=(const MDnsCache::Key& other) =
    default;

MDnsCache::Key::~Key() = default;

bool MDnsCache::Key::operator<(const MDnsCache::Key& other) const {
  return std::tie(name_lowercase_, type_, optional_) <
         std::tie(other.name_lowercase_, other.type_, other.optional_);
}

bool MDnsCache::Key::operator==(const MDnsCache::Key& key) const {
  return type_ == key.type_ && name_lowercase_ == key.name_lowercase_ &&
         optional_ == key.optional_;
}

// static
MDnsCache::Key MDnsCache::Key::CreateFor(const RecordParsed* record) {
  return Key(record->type(),
             record->name(),
             GetOptionalFieldForRecord(record));
}

MDnsCache::MDnsCache()
    : index_(dns_mdns_cache::new_cache()), entry_limit_(kDefaultEntryLimit) {}

MDnsCache::~MDnsCache() = default;

const RecordParsed* MDnsCache::LookupKey(const Key& key) {
  const size_t id = index_->lookup(
      base::SpanToRustSlice(base::as_byte_span(key.name_lowercase())),
      key.type(), base::SpanToRustSlice(base::as_byte_span(key.optional())));
  return id ? records_.at(id).get() : nullptr;
}

MDnsCache::UpdateType MDnsCache::UpdateDnsRecord(
    std::unique_ptr<const RecordParsed> record) {
  const auto optional = GetOptionalFieldForRecord(record.get());
  const auto name = base::SpanToRustSlice(base::as_byte_span(record->name()));
  const auto discriminator =
      base::SpanToRustSlice(base::as_byte_span(optional));
  const size_t existing = index_->lookup(name, record->type(), discriminator);
  const bool goodbye = record->ttl() == 0;
  const size_t id = index_->upsert(
      name, record->type(), discriminator,
      dns_mdns_cache::expiration(record->time_created().ToInternalValue(),
                                 record->ttl()),
      goodbye);
  if (!id) {
    return NoChange;
  }
  const auto change =
      !existing ? RecordAdded
      : !goodbye && !record->IsEqual(records_.at(existing).get(), true)
          ? RecordChanged
          : NoChange;
  if (existing) {
    records_.erase(existing);
  }
  records_.emplace(id, std::move(record));
  return change;
}

void MDnsCache::CleanupRecords(
    base::Time now,
    const RecordRemovedCallback& record_removed_callback) {
  auto cleanup = index_->start_cleanup(now.ToInternalValue(), entry_limit_);
  auto weak_this = weak_factory_.GetWeakPtr();
  while (const size_t id = cleanup->next_removed(*index_)) {
    record_removed_callback.Run(records_.at(id).get());
    if (!weak_this) {
      return;
    }
    if (cleanup->erase_removed(*index_, id)) {
      records_.erase(id);
    }
  }
  cleanup->finish(*index_);
}

void MDnsCache::FindDnsRecords(uint32_t type,
                               const std::string& name,
                               std::vector<const RecordParsed*>* results,
                               base::Time now) const {
  DCHECK(results);
  results->clear();
  for (size_t id : index_->find(base::SpanToRustSlice(base::as_byte_span(name)),
                                type, now.ToInternalValue())) {
    results->push_back(records_.at(id).get());
  }
}

base::Time MDnsCache::next_expiration() const {
  return base::Time::FromInternalValue(index_->next_expiration());
}

std::unique_ptr<const RecordParsed> MDnsCache::RemoveRecord(
    const RecordParsed* record) {
  const Key key = Key::CreateFor(record);
  const auto name =
      base::SpanToRustSlice(base::as_byte_span(key.name_lowercase()));
  const auto discriminator =
      base::SpanToRustSlice(base::as_byte_span(key.optional()));
  const size_t id = index_->lookup(name, key.type(), discriminator);
  if (!id || records_.at(id).get() != record) {
    return nullptr;
  }
  CHECK(index_->remove(name, key.type(), discriminator, id));
  return std::move(records_.extract(id).mapped());
}

bool MDnsCache::IsCacheOverfilled() const {
  return index_->overfilled(entry_limit_);
}

// static
std::string MDnsCache::GetOptionalFieldForRecord(const RecordParsed* record) {
  switch (record->type()) {
    case PtrRecordRdata::kType: {
      const PtrRecordRdata* rdata = record->rdata<PtrRecordRdata>();
      return rdata->ptrdomain();
    }
    default:  // Most records are considered unique for our purposes
      return "";
  }
}

}  // namespace net
