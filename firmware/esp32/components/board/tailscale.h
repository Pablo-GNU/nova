#pragma once
#include "ui/settings_view.h"
typedef struct { settings_tailscale state; char ip[16]; char name[254]; char login_url[160]; } tailscale_status;
void tailscale_network_up(void);
void tailscale_network_down(void);
void tailscale_get(tailscale_status *out);
void *tailscale_acquire(void);
void tailscale_release(void);
int tailscale_linked(void);
int tailscale_reset(void);
int tailscale_needs_restart(void);
void tailscale_path(int tunnel);
int tailscale_using_tunnel(void);
void tailscale_log(const char *event);
