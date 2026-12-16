# Nova control

El estado se guarda en `%LOCALAPPDATA%\nova-control`. Para cambiar la dirección de escucha del emparejamiento, creá `settings.json` en ese directorio, por ejemplo:

```json
{"listen":"0.0.0.0:7447"}
```

Si no existe el archivo se usa esa dirección por defecto. Un archivo JSON o una dirección inválida se informa como error; corregilo y reiniciá la aplicación. La dirección `0.0.0.0` escucha en todas las interfaces: usá la IP de la máquina Windows desde core. Permití el puerto configurado en redes privadas mientras emparejás; Nova no modifica el firewall.
