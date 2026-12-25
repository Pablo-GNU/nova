#include "nova/parse.h"
#include <stdio.h>
#include <string.h>
int main(void) {
    char line[8192]; nova_msg_t m;
    while (fgets(line,sizeof line,stdin)) {
        size_t n=strlen(line); if (!n || line[n-1]!='\n') return 1;
        if (nova_parse(line,n-1,&m)) return 1;
        printf("%s %s %s ",m.id,m.node,m.has_ref ? m.ref : "-");
        switch (m.kind) {
        case NOVA_MSG_HELLO_ACK: printf("hello_ack %llu %llu %llu %llu %s %llu",(unsigned long long)m.data.hello_ack.accepted_version,(unsigned long long)m.data.hello_ack.heartbeat_interval_secs,(unsigned long long)m.data.hello_ack.server_time_ms,(unsigned long long)m.data.hello_ack.accepted_minor,m.data.hello_ack.features[0],(unsigned long long)m.data.hello_ack.max_listen_secs.value); break;
        case NOVA_MSG_HEARTBEAT: printf("heartbeat %llu",(unsigned long long)m.data.heartbeat.timestamp_ms); break;
        case NOVA_MSG_LISTEN_ACCEPT: printf("listen.accept %u %s %u %u %u",m.data.listen_accept.stream_id,m.data.listen_accept.codec,m.data.listen_accept.sample_rate,m.data.listen_accept.frame_ms,m.data.listen_accept.max_secs); break;
        case NOVA_MSG_LISTEN_REJECT: printf("listen.reject %s",m.data.listen_reject.reason); break;
        case NOVA_MSG_LISTEN_END: printf("listen.end %u %s",m.data.listen_end.stream_id,m.data.listen_end.reason); break;
        case NOVA_MSG_TRANSCRIPT: printf("transcript %u %s %d %s",m.data.transcript.stream_id,m.data.transcript.text,m.data.transcript.final_,m.data.transcript.provider.value); break;
        case NOVA_MSG_SPEAK_START: printf("speak.start %llu %u %s %u %s",(unsigned long long)m.data.speak_start.turn_id,m.data.speak_start.stream_id,m.data.speak_start.codec,m.data.speak_start.sample_rate,m.data.speak_start.text); break;
        case NOVA_MSG_SPEAK_END: printf("speak.end %u %d",m.data.speak_end.stream_id,m.data.speak_end.reason.present); break;
        case NOVA_MSG_TEXT_REPLY: printf("text.reply %s %s %llu %s %d",m.data.text_reply.ref,m.data.text_reply.kind,(unsigned long long)m.data.text_reply.turn_id.value,m.data.text_reply.text.value,m.data.text_reply.aborted.value); break;
        case NOVA_MSG_TURN_EVENT: printf("turn.event %s %llu %s %s %s %llu",m.data.turn_event.conversation_id.value,(unsigned long long)m.data.turn_event.turn_id,m.data.turn_event.origin,m.data.turn_event.kind,m.data.turn_event.text.value,(unsigned long long)m.data.turn_event.position.value); break;
        case NOVA_MSG_ERROR: printf("error %s %s %s",m.data.error.code,m.data.error.message,m.data.error.ref.value); break;
        case NOVA_MSG_OTHER: printf("other"); break;
        }
        putchar('\n');
    }
    return ferror(stdin) ? 1 : 0;
}
