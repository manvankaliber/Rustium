// Copyright 2022 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/http/http_no_vary_search_data.h"

#include <algorithm>
#include <cstdint>
#include <optional>
#include <string_view>
#include <utility>
#include <vector>

#include "base/check.h"
#include "base/containers/flat_set.h"
#include "base/containers/span.h"
#include "base/containers/to_vector.h"
#include "base/feature_list.h"
#include "base/metrics/histogram_macros.h"
#include "base/notreached.h"
#include "base/strings/escape.h"
#include "base/strings/string_util.h"
#include "base/strings/string_view_rust.h"
#include "base/strings/string_view_util.h"
#include "base/types/expected.h"
#include "net/base/features.h"
#include "net/base/pickle.h"
#include "net/base/url_unescape_iterator.h"
#include "net/base/url_util.h"
#include "net/http/http_response_headers.h"
#include "net/http/no_vary_search.rs.h"
#include "net/http/structured_headers.h"
#include "url/gurl.h"

namespace net {

namespace {

namespace keys {
constexpr std::string_view kKeyOrder = "key-order";
constexpr std::string_view kParams = "params";
constexpr std::string_view kExcept = "except";
}  // namespace keys

using ParseError = HttpNoVarySearchData::ParseErrorEnum;

auto AsRustBytes(std::string_view bytes) {
  return base::StringViewToRustSlice(bytes);
}

template <typename T>
rust::Slice<const T> AsRustSlice(const std::vector<T>& entries) {
  return rust::Slice<const T>(entries);
}

// Project the structured fields parser's result without interpreting its keys
// or losing the distinction between an inner list and any kind of bare item.
struct DictionaryView {
  explicit DictionaryView(const structured_headers::Dictionary& dictionary) {
    members.reserve(dictionary.size());
    for (const auto& [key, member] : dictionary) {
      auto kind = no_vary_search::MemberKind::Other;
      const size_t list_begin = item_is_string.size();
      if (const auto* item = member.GetIfItem()) {
        if (const bool* value = item->item.GetIfBoolean()) {
          kind = *value ? no_vary_search::MemberKind::True
                        : no_vary_search::MemberKind::False;
        }
      } else if (const auto* list = member.GetIfInnerList()) {
        kind = no_vary_search::MemberKind::List;
        for (const auto& item : list->items) {
          item_is_string.push_back(item.item.is_string());
        }
      }
      members.push_back(
          {AsRustBytes(key), kind, list_begin, item_is_string.size()});
    }
  }

  std::vector<no_vary_search::DictionaryMember> members;
  std::vector<uint8_t> item_is_string;
};

ParseError ToParseError(no_vary_search::DictionaryStatus status) {
  switch (status) {
    case no_vary_search::DictionaryStatus::Ok:
      return ParseError::kOk;
    case no_vary_search::DictionaryStatus::DefaultValue:
      return ParseError::kDefaultValue;
    case no_vary_search::DictionaryStatus::UnknownKey:
      return ParseError::kUnknownDictionaryKey;
    case no_vary_search::DictionaryStatus::NonBooleanKeyOrder:
      return ParseError::kNonBooleanKeyOrder;
    case no_vary_search::DictionaryStatus::ParamsNotStringList:
      return ParseError::kParamsNotStringList;
    case no_vary_search::DictionaryStatus::ExceptNotStringList:
      return ParseError::kExceptNotStringList;
    case no_vary_search::DictionaryStatus::ExceptWithoutTrueParams:
      return ParseError::kExceptWithoutTrueParams;
  }
  NOTREACHED();
}

std::string DecodeQueryComponent(std::string_view component) {
  const auto decoded = MakeUrlUnescapeRange(component);
  return std::string(decoded.begin(), decoded.end());
}

class QueryView {
 public:
  explicit QueryView(const GURL& url) {
    for (QueryIterator it(url); !it.IsAtEnd(); it.Advance()) {
      keys_.push_back(DecodeQueryComponent(it.GetKey()));
      values_.push_back(it.GetValue());
    }
    entries_.reserve(keys_.size());
    for (size_t i = 0; i < keys_.size(); ++i) {
      entries_.push_back({AsRustBytes(keys_[i]), AsRustBytes(values_[i])});
    }
  }

  QueryView(const QueryView&) = delete;
  QueryView& operator=(const QueryView&) = delete;

  rust::Slice<const no_vary_search::QueryParam> entries() const {
    return AsRustSlice(entries_);
  }

  std::string_view escaped_value(size_t index) const { return values_[index]; }

 private:
  std::vector<std::string> keys_;
  std::vector<std::string_view> values_;
  std::vector<no_vary_search::QueryParam> entries_;
};

std::vector<no_vary_search::Bytes> BorrowNames(
    const base::flat_set<std::string>& names) {
  return base::ToVector(names, [](const std::string& name) {
    return no_vary_search::Bytes{AsRustBytes(name)};
  });
}

std::vector<structured_headers::ParameterizedItem> ToParameterizedItems(
    const base::flat_set<std::string>& affected_params) {
  return base::ToVector(affected_params, [](const std::string& param) {
    return structured_headers::ParameterizedItem(structured_headers::Item(
        structured_headers::Item::string,
        base::EscapeQueryParamValue(param, /*use_plus=*/true)));
  });
}

}  // namespace

HttpNoVarySearchData::HttpNoVarySearchData() = default;
HttpNoVarySearchData::HttpNoVarySearchData(const HttpNoVarySearchData&) =
    default;
HttpNoVarySearchData::HttpNoVarySearchData(HttpNoVarySearchData&&) = default;
HttpNoVarySearchData::~HttpNoVarySearchData() = default;
HttpNoVarySearchData& HttpNoVarySearchData::operator=(
    const HttpNoVarySearchData&) = default;
HttpNoVarySearchData& HttpNoVarySearchData::operator=(HttpNoVarySearchData&&) =
    default;

std::vector<std::string> HttpNoVarySearchData::GetAffectedParams() const {
  return std::vector<std::string>(affected_params_.begin(),
                                  affected_params_.end());
}

bool HttpNoVarySearchData::AreEquivalent(const GURL& a, const GURL& b) const {
  CHECK(a.is_valid());
  CHECK(b.is_valid());
  if (!no_vary_search::same_base_url(AsRustBytes(a.possibly_invalid_spec()),
                                     AsRustBytes(b.possibly_invalid_spec()))) {
    return false;
  }

  const QueryView a_query(a);
  const QueryView b_query(b);
  const auto names = BorrowNames(affected_params_);
  const auto comparison = no_vary_search::compare_queries(
      a_query.entries(), b_query.entries(), AsRustSlice(names),
      vary_by_default_, vary_on_key_order_);
  return comparison.same_keys &&
         std::ranges::all_of(
             comparison.values_to_compare, [&](const auto& pair) {
               return EqualsAfterUrlDecoding(a_query.escaped_value(pair.left),
                                             b_query.escaped_value(pair.right));
             });
}

std::string HttpNoVarySearchData::CanonicalizeQuery(const GURL& url) const {
  const QueryView query(url);
  const auto names = BorrowNames(affected_params_);
  const auto order =
      no_vary_search::retained_indices(query.entries(), AsRustSlice(names),
                                       vary_by_default_, vary_on_key_order_);
  std::vector<std::string> decoded_values;
  decoded_values.reserve(order.size());
  for (size_t index : order) {
    decoded_values.push_back(DecodeQueryComponent(query.escaped_value(index)));
  }
  const auto values =
      base::ToVector(decoded_values, [](const std::string& value) {
        return no_vary_search::Bytes{AsRustBytes(value)};
      });
  const auto canonical = no_vary_search::serialize_query(
      query.entries(), AsRustSlice(values), rust::Slice<const size_t>(order));
  if (canonical.empty()) {
    return {};
  }
  return std::string(base::as_string_view(base::span(canonical)));
}

// static
HttpNoVarySearchData HttpNoVarySearchData::CreateFromNoVaryParams(
    const std::vector<std::string>& no_vary_params,
    bool vary_on_key_order) {
  // Check that this call creates a non-default configuration.
  CHECK(!vary_on_key_order || !no_vary_params.empty());

  HttpNoVarySearchData no_vary_search;
  no_vary_search.vary_on_key_order_ = vary_on_key_order;
  no_vary_search.affected_params_.insert(no_vary_params.cbegin(),
                                         no_vary_params.cend());
  return no_vary_search;
}

// static
HttpNoVarySearchData HttpNoVarySearchData::CreateFromVaryParams(
    const std::vector<std::string>& vary_params,
    bool vary_on_key_order) {
  HttpNoVarySearchData no_vary_search;
  no_vary_search.vary_on_key_order_ = vary_on_key_order;
  no_vary_search.vary_by_default_ = false;
  no_vary_search.affected_params_.insert(vary_params.cbegin(),
                                         vary_params.cend());
  return no_vary_search;
}

// static
base::expected<HttpNoVarySearchData, HttpNoVarySearchData::ParseErrorEnum>
HttpNoVarySearchData::ParseFromHeaderValue(std::string_view value) {
  // The no-vary-search header is a dictionary type structured field.
  const auto dict = structured_headers::ParseDictionary(value);
  if (!dict.has_value()) {
    // We don't recognize anything else. So this is an authoring error.
    return base::unexpected(ParseErrorEnum::kNotDictionary);
  }

  const DictionaryView dictionary(*dict);
  const auto members = AsRustSlice(dictionary.members);
  const bool has_unrecognized_keys =
      no_vary_search::has_unrecognized_keys(members);
  UMA_HISTOGRAM_BOOLEAN("Net.HttpNoVarySearch.HasUnrecognizedKeys",
                        has_unrecognized_keys);
  const bool reject_unknown =
      has_unrecognized_keys &&
      !base::FeatureList::IsEnabled(
          features::kNoVarySearchIgnoreUnrecognizedKeys);

  const auto rules = no_vary_search::parse_dictionary(
      members, AsRustSlice(dictionary.item_is_string), reject_unknown);
  if (rules.status != no_vary_search::DictionaryStatus::Ok) {
    return base::unexpected(ToParseError(rules.status));
  }

  HttpNoVarySearchData result;
  result.vary_on_key_order_ = rules.vary_on_key_order;
  result.vary_by_default_ = rules.vary_by_default;
  if (rules.affected_member < dict->size()) {
    const auto& items = (*dict)[rules.affected_member].GetIfInnerList()->items;
    auto decoded = base::ToVector(items, [](const auto& item) {
      return UnescapePercentEncodedUrl(*item.item.GetIfString());
    });
    result.affected_params_ = base::flat_set<std::string>(std::move(decoded));
  }
  return result;
}

// static
base::expected<HttpNoVarySearchData, HttpNoVarySearchData::ParseErrorEnum>
HttpNoVarySearchData::ParseFromHeaders(
    const HttpResponseHeaders& response_headers) {
  std::optional<std::string> normalized_header =
      response_headers.GetNormalizedHeader("No-Vary-Search");
  if (!normalized_header) {
    // This means there is no No-Vary-Search header.
    return base::unexpected(ParseErrorEnum::kOk);
  }

  return ParseFromHeaderValue(*normalized_header);
}

// static
bool HttpNoVarySearchData::HasBooleanParamsMember(
    std::string_view header_value) {
  const auto dict = structured_headers::ParseDictionary(header_value);
  if (!dict.has_value()) {
    return false;
  }
  const DictionaryView dictionary(*dict);
  return no_vary_search::has_boolean_params(AsRustSlice(dictionary.members));
}

bool HttpNoVarySearchData::operator==(const HttpNoVarySearchData& rhs) const =
    default;
std::strong_ordering HttpNoVarySearchData::operator<=>(
    const HttpNoVarySearchData& rhs) const = default;

// LINT.IfChange(Serialization)
void PickleTraits<HttpNoVarySearchData>::Serialize(
    base::Pickle& pickle,
    const HttpNoVarySearchData& value) {
  WriteToPickle(pickle, HttpNoVarySearchData::kMagicNumber,
                value.affected_params_, value.vary_on_key_order_,
                value.vary_by_default_);
}

std::optional<HttpNoVarySearchData>
PickleTraits<HttpNoVarySearchData>::Deserialize(base::PickleIterator& iter) {
  HttpNoVarySearchData result;
  uint32_t magic_number = 0u;
  if (!ReadPickleInto(iter, magic_number, result.affected_params_,
                      result.vary_on_key_order_, result.vary_by_default_)) {
    return std::nullopt;
  }

  if (magic_number != HttpNoVarySearchData::kMagicNumber) {
    return std::nullopt;
  }

  if (result.vary_by_default_ && result.vary_on_key_order_ &&
      result.affected_params_.empty()) {
    // This is the default configuration in the absence of a No-Vary-Search
    // header, and should never be stored in a HttpNoVarySearchData object.
    return std::nullopt;
  }

  return result;
}

size_t PickleTraits<HttpNoVarySearchData>::PickleSize(
    const HttpNoVarySearchData& value) {
  return EstimatePickleSize(HttpNoVarySearchData::kMagicNumber,
                            value.affected_params_, value.vary_on_key_order_,
                            value.vary_by_default_);
}
// LINT.ThenChange(//net/http/http_no_vary_search_data.h:MagicNumber)

std::ostream& operator<<(std::ostream& ostream,
                         const HttpNoVarySearchData& no_vary_search_data) {
  no_vary_search_data.DescribeForLog(ostream);
  return ostream;
}

void HttpNoVarySearchData::DescribeForLog(std::ostream& ostream) const {
  ostream << std::boolalpha;
  ostream << "HttpNoVarySearchData{";
  ostream << "vary_on_key_order: " << vary_on_key_order_ << ", ";
  ostream << "vary_by_default: " << vary_by_default_ << ", ";
  ostream << R"(affected_params: [")"
          << base::JoinString(affected_params_, R"(", ")") << R"("])";
  ostream << "}";
}

std::optional<std::string> HttpNoVarySearchData::SerializeToString() const {
  std::vector<structured_headers::DictionaryMember> members;

  if (!vary_on_key_order_) {
    members.emplace_back(keys::kKeyOrder, structured_headers::Item(true));
  }

  if (vary_by_default_) {
    if (!affected_params_.empty()) {
      members.emplace_back(keys::kParams,
                           ToParameterizedItems(affected_params_));
    }
  } else {
    members.emplace_back(keys::kParams, structured_headers::Item(true));

    if (!affected_params_.empty()) {
      members.emplace_back(keys::kExcept,
                           ToParameterizedItems(affected_params_));
    }
  }

  return structured_headers::SerializeDictionary(
      structured_headers::Dictionary(std::move(members)));
}

}  // namespace net
