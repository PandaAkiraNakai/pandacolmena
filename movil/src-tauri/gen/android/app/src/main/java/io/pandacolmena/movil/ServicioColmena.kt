package io.pandacolmena.movil

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder

/**
 * Servicio en primer plano: mantiene viva la app (y sus conexiones SSH con la laptop y la torre)
 * cuando sales de ella, para que lleguen los avisos de los agentes. Deja un aviso fijo y discreto
 * con un botón «Salir» que cierra todo.
 */
class ServicioColmena : Service() {
    companion object {
        const val CANAL = "colmena-conexion"
        const val SALIR = "io.pandacolmena.movil.SALIR"
        /// Id del aviso fijo, lejos de los de los agentes.
        const val AVISO_FIJO = 0x7fff0001

        fun iniciar(ctx: Context) {
            val i = Intent(ctx, ServicioColmena::class.java)
            if (Build.VERSION.SDK_INT >= 26) ctx.startForegroundService(i) else ctx.startService(i)
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == SALIR) {
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            android.os.Process.killProcess(android.os.Process.myPid())
            return START_NOT_STICKY
        }
        val nm = getSystemService(NotificationManager::class.java)
        if (Build.VERSION.SDK_INT >= 26) {
            nm.createNotificationChannel(
                NotificationChannel(CANAL, "Conexión con los equipos", NotificationManager.IMPORTANCE_MIN)
            )
        }
        val abrir = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE
        )
        val salir = PendingIntent.getService(
            this, 1, Intent(this, ServicioColmena::class.java).setAction(SALIR), PendingIntent.FLAG_IMMUTABLE
        )
        val b = if (Build.VERSION.SDK_INT >= 26) Notification.Builder(this, CANAL) else Notification.Builder(this)
        val aviso = b.setContentTitle("PandaColmena conectada")
            .setContentText("Te avisa cuando un agente termina o te necesita")
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentIntent(abrir)
            .setOngoing(true)
            .addAction(Notification.Action.Builder(null, "Salir", salir).build())
            .build()
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(AVISO_FIJO, aviso, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else {
            startForeground(AVISO_FIJO, aviso)
        }
        // Si el sistema lo mata no se revive solo: sin la app no hay conexiones que mantener.
        return START_NOT_STICKY
    }
}
