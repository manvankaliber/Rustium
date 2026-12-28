// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/nqe/effective_connection_type.h"

#include <stdint.h>

#include <array>
#include <string_view>

#include "base/notreached.h"
#include "net/nqe/quality_parameters.rs.h"

namespace net {

const char kEffectiveConnectionTypeUnknown[] = "Unknown";
const char kEffectiveConnectionTypeOffline[] = "Offline";
const char kEffectiveConnectionTypeSlow2G[] = "Slow-2G";
const char kEffectiveConnectionType2G[] = "2G";
const char kEffectiveConnectionType3G[] = "3G";
const char kEffectiveConnectionType4G[] = "4G";

namespace {

static_assert(EFFECTIVE_CONNECTION_TYPE_UNKNOWN == 0 &&
              EFFECTIVE_CONNECTION_TYPE_OFFLINE == 1 &&
              EFFECTIVE_CONNECTION_TYPE_SLOW_2G == 2 &&
              EFFECTIVE_CONNECTION_TYPE_2G == 3 &&
              EFFECTIVE_CONNECTION_TYPE_3G == 4 &&
              EFFECTIVE_CONNECTION_TYPE_4G == 5 &&
              EFFECTIVE_CONNECTION_TYPE_LAST == 6);

constexpr std::array<const char*, 7> kEffectiveConnectionTypeNames = {
    kEffectiveConnectionTypeUnknown,
    kEffectiveConnectionTypeOffline,
    kEffectiveConnectionTypeSlow2G,
    kEffectiveConnectionType2G,
    kEffectiveConnectionType3G,
    kEffectiveConnectionType4G,
    "Slow2G"};

const char* GetName(EffectiveConnectionType type, bool deprecated) {
  const int32_t name_index =
      quality_parameters::effective_type_name_index(type, deprecated);
  if (name_index < 0) {
    NOTREACHED();
  }
  return kEffectiveConnectionTypeNames[name_index];
}

}  // namespace

const char* GetNameForEffectiveConnectionType(EffectiveConnectionType type) {
  return GetName(type, false);
}

std::optional<EffectiveConnectionType> GetEffectiveConnectionTypeForName(
    std::string_view connection_type_name) {
  const int32_t type = quality_parameters::effective_type_for_name(
      {reinterpret_cast<const uint8_t*>(connection_type_name.data()),
       connection_type_name.size()});
  if (type < 0) {
    return std::nullopt;
  }
  return static_cast<EffectiveConnectionType>(type);
}

const char* DeprecatedGetNameForEffectiveConnectionType(
    EffectiveConnectionType type) {
  return GetName(type, true);
}

}  // namespace net
