// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef NET_HTTP_HTTP_CACHE_WRITERS_H_
#define NET_HTTP_HTTP_CACHE_WRITERS_H_

#include <cstddef>
#include <map>
#include <memory>

#include "base/memory/raw_ptr.h"
#include "base/memory/weak_ptr.h"
#include "base/time/time.h"
#include "net/base/completion_once_callback.h"
#include "net/http/http_cache.h"
#include "net/http/http_response_info.h"
#include "third_party/rust/cxx/v1/cxx.h"

namespace net {

namespace http_cache_writers {
struct IoResult;
struct WritersState;
}  // namespace http_cache_writers

class CacheBodyCompressor;
class HttpResponseInfo;
class IOBuffer;
class PartialData;

// If multiple HttpCache::Transactions are accessing the same cache entry
// simultaneously, their access to the data read from network is synchronized
// by HttpCache::Writers. This enables each of those transactions to drive
// reading the response body from the network ensuring a slow consumer does not
// starve other consumers of the same resource.
//
// Writers represents the set of all HttpCache::Transactions that are reading
// from the network using the same network transaction and writing to the same
// cache entry. It is owned by the ActiveEntry. The writers object must be
// deleted when HttpCache::WritersDoneWritingToEntry is called as it doesn't
// expect any of its ongoing IO transactions (e.g., network reads or cache
// writers) to complete after that point and won't know what to do with them.
class NET_EXPORT_PRIVATE HttpCache::Writers {
 public:
  // This is the information maintained by Writers in the context of each
  // transaction.
  // |partial| is owned by the transaction and to be sure there are no
  // dangling pointers, it must be ensured that transaction's reference and
  // this information will be removed from writers once the transaction is
  // deleted.
  struct NET_EXPORT_PRIVATE TransactionInfo {
    TransactionInfo(PartialData* partial,
                    bool truncated,
                    HttpResponseInfo info);
    ~TransactionInfo();
    TransactionInfo& operator=(const TransactionInfo&);
    TransactionInfo(const TransactionInfo&);

    raw_ptr<PartialData> partial;
    bool truncated;
    HttpResponseInfo response_info;
  };

  // |cache| and |entry| must outlive this object.
  Writers(HttpCache* cache, scoped_refptr<HttpCache::ActiveEntry> entry);

  Writers(const Writers&) = delete;
  Writers& operator=(const Writers&) = delete;

  ~Writers();

  // Retrieves data from the network transaction associated with the Writers
  // object. This may be done directly (via a network read into |*buf->data()|)
  // or indirectly (by copying from another transactions buffer into
  // |*buf->data()| on network read completion) depending on whether or not a
  // read is currently in progress. May return the result synchronously or
  // return ERR_IO_PENDING: if ERR_IO_PENDING is returned, |callback| will be
  // run to inform the consumer of the result of the Read().
  // |transaction| may be removed while Read() is ongoing. In that case Writers
  // will still complete the Read() processing but will not invoke the
  // |callback|.
  int Read(scoped_refptr<IOBuffer> buf,
           int buf_len,
           CompletionOnceCallback callback,
           Transaction* transaction);

  // Invoked when StopCaching is called on a member transaction.
  // It stops caching only if there are no other transactions. Returns true if
  // caching can be stopped.
  // |keep_entry| should be true if the entry needs to be preserved after
  // truncation.
  bool StopCaching(bool keep_entry);

  // Membership functions like AddTransaction and RemoveTransaction are invoked
  // by HttpCache on behalf of the HttpCache::Transaction.

  // Adds an HttpCache::Transaction to Writers.
  // Should only be invoked if CanAddWriters() returns true.
  // |parallel_writing_pattern| governs whether writing is an exclusive
  // operation implying that Writers can contain at most one transaction till
  // the completion of the response body. It is illegal to invoke with
  // |parallel_writing_pattern| as PARALLEL_WRITING_NOT_JOIN*  if there is
  // already a transaction present.
  // |transaction| can be destroyed at any point and it should invoke
  // HttpCache::DoneWithEntry() during its destruction. This will also ensure
  // any pointers in |info| are not accessed after the transaction is destroyed.
  void AddTransaction(Transaction* transaction,
                      ParallelWritingPattern initial_writing_pattern,
                      RequestPriority priority,
                      const TransactionInfo& info);

  // Invoked when the transaction is done working with the entry.
  void RemoveTransaction(Transaction* transaction, bool success);

  // Invoked when there is a change in a member transaction's priority or a
  // member transaction is removed.
  void UpdatePriority();

  // Returns true if this object is empty.
  bool IsEmpty() const;

  // Returns true if |transaction| is part of writers.
  bool HasTransaction(const Transaction* transaction) const;

  // Returns true if more writers can be added for shared writing. Also fills in
  // the |reason| for why a transaction cannot be added.
  bool CanAddWriters(ParallelWritingPattern* reason);

  // Returns if only one transaction can be a member of writers.
  bool IsExclusive() const;

  // Returns the network transaction which may be nullptr for range requests.
  const HttpTransaction* network_transaction() const {
    return network_transaction_.get();
  }

  void CloseConnectionOnDestruction();

  // Returns the load state of the |network_transaction_| if present else
  // returns LOAD_STATE_IDLE.
  LoadState GetLoadState() const;

  // Sets the network transaction argument to |network_transaction_|. Must be
  // invoked before Read can be invoked.
  void SetNetworkTransaction(
      Transaction* transaction,
      std::unique_ptr<HttpTransaction> network_transaction);

  // Resets the network transaction to nullptr. Required for range requests as
  // they might use the current network transaction only for part of the
  // request. Must only be invoked for range requests.
  void ResetNetworkTransaction();

  // Returns if response is only being read from the network.
  bool network_read_only() const;

  // Returns true if the writer is compressing body data for cache storage.
  // When true, the active writer must read from network (not cache) because
  // disk bytes are compressed while read_offset_ tracks uncompressed bytes.
  bool compressing_for_cache() const;

  // Returns true if a new transaction can join this Writers group. Returns
  // false if compression is active and data has already been processed,
  // because a late-joiner would receive network data from the current offset
  // but interpret it as offset 0, causing silent data corruption.
  bool CanJoin() const;

  int GetTransactionsCount() const;

  // Returns the current priority of the request. It is always the maximum of
  // all the writer transactions.
  RequestPriority priority() const { return priority_; }

 private:
  friend class WritersTest;

  // The Rust controller uses transaction identities. These maps retain the
  // native pointer associations and the resources for pending reads.
  struct WaitingForRead {
    scoped_refptr<IOBuffer> buffer;
    CompletionOnceCallback callback;
  };
  using TransactionMap = std::map<Transaction*, raw_ptr<PartialData>>;

  static size_t WriterId(const Transaction* transaction);
  int DoLoop(int result);
  CompletionOnceCallback MakeIOCallback();
  void OnIOComplete(int result);

  http_cache_writers::IoResult WriteBody(int num_bytes, bool try_compression);
  http_cache_writers::IoResult FinalizeCompression();
  http_cache_writers::IoResult WriteCompressedMetadata();
  bool ShouldCompressForCache() const;
  void InitCompression();

  void NotifyWaiter(Transaction* transaction, int result);
  bool EraseTransaction(Transaction* transaction, int result);
  void PromoteReaders();
  void SetCacheCallback(bool success, TransactionSet make_readers);
  bool ShouldTruncate();
  bool SetEncodedBodySize();
  scoped_refptr<IOBuffer> PickleResponseInfo(bool truncated);
  void WriteResponseInfo(bool truncated);

  rust::Box<http_cache_writers::WritersState> state_;
  raw_ptr<HttpCache> const cache_;
  scoped_refptr<HttpCache::ActiveEntry> entry_;
  std::unique_ptr<HttpTransaction> network_transaction_;

  scoped_refptr<IOBuffer> read_buf_;
  std::unique_ptr<CacheBodyCompressor> compressor_;
  scoped_refptr<IOBuffer> metadata_buf_;
  std::map<Transaction*, WaitingForRead> waiting_for_read_;
  TransactionMap all_writers_;

  RequestPriority priority_ = MINIMUM_PRIORITY;
  // Use the newest writer's response when rewriting cache metadata.
  HttpResponseInfo response_info_truncation_;
  bool should_keep_entry_ = true;
  base::TimeTicks last_disk_cache_access_start_time_;

  CompletionOnceCallback callback_;
  // Run only at the end of DoLoop because the cache may destroy this writer.
  base::OnceClosure cache_callback_;
  base::WeakPtrFactory<Writers> weak_factory_{this};
};

}  // namespace net

#endif  // NET_HTTP_HTTP_CACHE_WRITERS_H_
