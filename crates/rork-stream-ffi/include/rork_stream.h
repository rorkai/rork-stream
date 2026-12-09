// A receive-only WebRTC client. See crates/rork-stream-ffi/src/lib.rs for each function's contract.

#ifndef RORK_STREAM_H
#define RORK_STREAM_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define RORK_STREAM_OK 0
#define RORK_STREAM_ERR_STATE (-1)
#define RORK_STREAM_ERR_SDP (-2)
#define RORK_STREAM_ERR_IO (-3)
#define RORK_STREAM_ERR_NO_ADDRESS (-4)
#define RORK_STREAM_ERR_NO_CHANNEL (-5)
#define RORK_STREAM_ERR_ARGUMENT (-6)

#define RORK_STREAM_INTERFACES_ALL 0
#define RORK_STREAM_INTERFACES_LOOPBACK 1

#define RORK_STREAM_PATH_DIRECT 1
#define RORK_STREAM_PATH_RELAY_UDP 2
#define RORK_STREAM_PATH_RELAY_TCP 3
#define RORK_STREAM_PATH_RELAY_TLS 4

#define RORK_STREAM_CODEC_H264 0
#define RORK_STREAM_CODEC_H265 1

#define RORK_STREAM_STATE_CHECKING 1
#define RORK_STREAM_STATE_ICE_CONNECTED 2
#define RORK_STREAM_STATE_CONNECTED 3
#define RORK_STREAM_STATE_DISCONNECTED 4
#define RORK_STREAM_STATE_CLOSED 5
#define RORK_STREAM_STATE_FAILED 6

typedef struct RorkStreamSession RorkStreamSession;

// The callbacks run on the session's own thread. Pointers they get are valid only during the call.
// rork_stream_session_stop and rork_stream_session_free wait for that thread to make its last
// callback, except when called from a callback, where they return at once and the last callbacks
// follow after it returns. on_release says when context can be freed.
typedef struct RorkStreamCallbacks {
    void *context;
    void (*on_state)(void *context, int32_t state);
    // codec is the RORK_STREAM_CODEC_* format the answer chose. rotation is the clockwise turn in
    // degrees, 0, 90, 180 or 270, that shows the picture upright.
    void (*on_video)(void *context, int32_t codec, const uint8_t *data, size_t len, uint64_t rtp_time,
                     bool keyframe, int32_t rotation);
    void (*on_channel_open)(void *context, int32_t channel);
    void (*on_channel_close)(void *context, int32_t channel);
    void (*on_channel_data)(void *context, int32_t channel, const uint8_t *data, size_t len, bool binary);
    // Media started to arrive over a RORK_STREAM_PATH_* path, at first and after each change.
    void (*on_path)(void *context, int32_t path);
    // Called exactly once, last, when the session no longer uses context, also when starting fails.
    void (*on_release)(void *context);
    // A candidate no offer carries, as the value of its a=candidate line, and the mid of the
    // bundled transport's media section, to trickle to the peer.
    void (*on_local_candidate)(void *context, const char *candidate, const char *mid);
} RorkStreamCallbacks;

// With relay_only the session uses only candidates relayed by the TURN servers it is given. With
// offer_h265 the video section offers H.265 ahead of H.264. str0m 0.26 ends an H.265 access unit
// where a fragmented NAL unit ends, so offer it only to senders that end each picture with its only
// slice.
RorkStreamSession *rork_stream_session_new(int32_t interfaces, bool relay_only, bool offer_h265);
void rork_stream_session_free(RorkStreamSession *session);
// The text of the last error on the calling thread, kept per thread like errno.
const char *rork_stream_session_last_error(const RorkStreamSession *session);

int32_t rork_stream_session_add_ice_server(const RorkStreamSession *session, const char *url,
                                           const char *username, const char *credential);
int32_t rork_stream_session_add_video(const RorkStreamSession *session);
int32_t rork_stream_session_add_audio(const RorkStreamSession *session);
int32_t rork_stream_session_add_channel(const RorkStreamSession *session, const char *label, bool ordered,
                                        int32_t max_retransmits);
// A channel on SCTP stream id (0 to 65534) that the peer sets up on its own too, never announced.
// The id has to be below the number of streams the peer allows, which the session cannot check, and
// a channel above it opens but the peer drops what is sent on it.
int32_t rork_stream_session_add_negotiated_channel(const RorkStreamSession *session, const char *label, int32_t id,
                                                   bool ordered, int32_t max_retransmits);

// Stores a string the caller frees with rork_stream_string_free in *offer, or null on failure.
int32_t rork_stream_session_create_offer(const RorkStreamSession *session, char **offer);
int32_t rork_stream_session_apply_answer(const RorkStreamSession *session, const char *sdp);
// Stores an offer that restarts ICE on a running session in *offer, freed like the first offer.
// A second call before the answer returns the same offer, with relay_only taken from it.
int32_t rork_stream_session_restart_ice(const RorkStreamSession *session, bool relay_only, char **offer);
// Adds a candidate the peer trickled, as its a=candidate line or the line's value, after the offer.
// ufrag is the ICE username fragment of the answer it belongs to, or NULL when the line names it or
// it belongs to the answer the session waits for, or the latest one. An empty candidate ends the
// peer's candidates. A candidate whose address is a host name is refused, since names are not
// resolved.
int32_t rork_stream_session_add_remote_candidate(const RorkStreamSession *session, const char *candidate,
                                                 const char *ufrag);

int32_t rork_stream_session_start(const RorkStreamSession *session, RorkStreamCallbacks callbacks);
int32_t rork_stream_session_send(const RorkStreamSession *session, int32_t channel, const uint8_t *data,
                                 size_t len, bool binary);
int32_t rork_stream_session_request_keyframe(const RorkStreamSession *session);
void rork_stream_session_stop(const RorkStreamSession *session);

void rork_stream_string_free(char *string);

#ifdef __cplusplus
}
#endif

#endif
