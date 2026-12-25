#include "ui/voice_status.h"

voice_status voice_status_map(nova_link_state link, nova_link_reason link_reason,
                              nova_voice_state voice, nova_voice_reason voice_reason,
                              int has_transcript, int has_reply, int muted)
{
    (void)has_transcript;
    (void)has_reply;
    if (link != NOVA_LINK_CONNECTED) {
        const char *text = "Conectando con Nova";
        if (link == NOVA_LINK_NETWORK_DOWN) {
            text = "Revisa tu wifi";
        } else if (link == NOVA_LINK_NO_CLOCK) {
            text = "Esperando la hora";
        } else if (link == NOVA_LINK_CERT_NOT_YET_VALID) {
            text = "Tu acceso aún no es válido";
        } else if (link == NOVA_LINK_CERT_EXPIRED) {
            text = "Tu acceso ha caducado";
        } else if (link_reason == NOVA_LINK_REASON_REFUSED) {
            text = "Nova no acepta este dispositivo";
        } else if (link == NOVA_LINK_WAITING) {
            text = "Intentando conectar";
        }
        return (voice_status){VOICE_OFFLINE, 0, text};
    }
    switch (voice) {
    case NOVA_VOICE_IDLE:
        if (muted && voice_reason != NOVA_VOICE_REASON_CORE_ERROR &&
            voice_reason != NOVA_VOICE_REASON_PLAYBACK) {
            return (voice_status){VOICE_IDLE, 0, "Activa el micrófono para hablar"};
        }
        if (voice_reason == NOVA_VOICE_REASON_NOTHING_HEARD) {
            return (voice_status){VOICE_IDLE, 1, "No te he oído"};
        }
        if (voice_reason == NOVA_VOICE_REASON_REJECTED) {
            return (voice_status){VOICE_IDLE, 1, "No puedo escucharte ahora"};
        }
        if (voice_reason == NOVA_VOICE_REASON_TIMEOUT) {
            return (voice_status){VOICE_IDLE, 1, "La espera ha sido demasiado larga"};
        }
        if (voice_reason == NOVA_VOICE_REASON_CONNECTION_LOST) {
            return (voice_status){VOICE_IDLE, 1, "Se perdió la conexión"};
        }
        if (voice_reason == NOVA_VOICE_REASON_CORE_ERROR) {
            return (voice_status){VOICE_ERROR, 1, "No puedo responder ahora"};
        }
        if (voice_reason == NOVA_VOICE_REASON_PLAYBACK) {
            return (voice_status){VOICE_ERROR, 1, "No puedo reproducir la respuesta"};
        }
        return (voice_status){VOICE_IDLE, 1, NULL};
    case NOVA_VOICE_LISTENING:
        return (voice_status){VOICE_LISTENING, 1, NULL};
    case NOVA_VOICE_THINKING:
        return (voice_status){VOICE_THINKING, 1, NULL};
    case NOVA_VOICE_SPEAKING:
        return (voice_status){VOICE_SPEAKING, 1, NULL};
    default:
        return (voice_status){VOICE_OFFLINE, 0, NULL};
    }
}
