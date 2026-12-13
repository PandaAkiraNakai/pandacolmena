package io.pandacolmena.movil

import android.os.Bundle
import android.view.View
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    // Android 16 dibuja de borde a borde: se deja el espacio de las barras del sistema y del
    // teclado, así la cabecera no queda bajo la barra de estado y el teclado no tapa la terminal.
    val raiz = findViewById<View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(raiz) { v, insets ->
      val b = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.ime())
      v.setPadding(b.left, b.top, b.right, b.bottom)
      WindowInsetsCompat.CONSUMED
    }
    // Mantiene las conexiones vivas al salir de la app, para que lleguen los avisos.
    ServicioColmena.iniciar(this)
  }
}
