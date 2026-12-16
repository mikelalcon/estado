package dev.estado.desktop

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.net.wifi.WifiManager
import android.os.Bundle
import android.speech.RecognizerIntent
import android.view.View
import android.view.ViewGroup
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import org.json.JSONObject

class MainActivity : TauriActivity() {
  private var voiceWebView: WebView? = null
  private var multicastLock: WifiManager.MulticastLock? = null

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge(
      statusBarStyle = SystemBarStyle.dark(Color.parseColor("#09090B")),
      navigationBarStyle = SystemBarStyle.dark(Color.parseColor("#09090B")),
    )
    super.onCreate(savedInstanceState)

    val root = findViewById<View>(android.R.id.content)
    root.setBackgroundColor(Color.parseColor("#09090B"))
    ViewCompat.setOnApplyWindowInsetsListener(root) { v, insets ->
      val bars = insets.getInsets(
        WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.ime()
      )
      v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      insets
    }

    val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
    multicastLock = wifi?.createMulticastLock("estado-mdns")?.apply {
      setReferenceCounted(false)
    }

    requestLocalNetworkPermissionIfNeeded()

    onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
      override fun handleOnBackPressed() {
        if (isBarcodeScannerActive()) {
          cancelActiveBarcodeScan()
          return
        }
        isEnabled = false
        onBackPressedDispatcher.onBackPressed()
        isEnabled = true
      }
    })
  }

  private fun isBarcodeScannerActive(): Boolean {
    val parent = voiceWebView?.parent as? ViewGroup ?: return false
    for (i in 0 until parent.childCount) {
      if (parent.getChildAt(i).javaClass.name == "androidx.camera.view.PreviewView") {
        return true
      }
    }
    return false
  }

  private fun cancelActiveBarcodeScan() {
    val js =
      "window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke('plugin:barcode-scanner|cancel').catch(function(){});"
    voiceWebView?.post {
      voiceWebView?.evaluateJavascript(js, null)
    }
  }

  private fun requestLocalNetworkPermissionIfNeeded() {
    val perm = "android.permission.ACCESS_LOCAL_NETWORK"
    val exists = try {
      packageManager.getPermissionInfo(perm, 0)
      true
    } catch (_: Exception) {
      false
    }
    if (exists && ContextCompat.checkSelfPermission(this, perm) != PackageManager.PERMISSION_GRANTED) {
      ActivityCompat.requestPermissions(this, arrayOf(perm), 4801)
    }
  }

  override fun onResume() {
    super.onResume()
    try {
      multicastLock?.acquire()
    } catch (_: Exception) {
    }
  }

  override fun onPause() {
    try {
      if (multicastLock?.isHeld == true) {
        multicastLock?.release()
      }
    } catch (_: Exception) {
    }
    super.onPause()
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    voiceWebView = webView
    webView.addJavascriptInterface(VoiceBridge(), "__estadoVoice")
  }

  private fun dispatchVoiceResult(text: String?, error: String?) {
    val payload = JSONObject().apply {
      if (text != null) put("text", text)
      if (error != null) put("error", error)
    }.toString()
    val js = "window.__estadoVoiceCallback && window.__estadoVoiceCallback($payload);"
    voiceWebView?.post {
      voiceWebView?.evaluateJavascript(js, null)
    }
  }

  private inner class VoiceBridge {
    @JavascriptInterface
    fun isAvailable(): Boolean = true

    @JavascriptInterface
    fun start(prompt: String) {
      runOnUiThread {
        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
          putExtra(
            RecognizerIntent.EXTRA_LANGUAGE_MODEL,
            RecognizerIntent.LANGUAGE_MODEL_FREE_FORM,
          )
          putExtra(
            RecognizerIntent.EXTRA_PROMPT,
            prompt.ifBlank { "Speak your reply" },
          )
        }
        try {
          launchActivityForResult(intent) { res ->
            if (res?.resultCode == Activity.RESULT_OK) {
              val spoken = res.data
                ?.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS)
                ?.firstOrNull()
                ?.trim()
                ?: ""
              if (spoken.isNotEmpty()) {
                dispatchVoiceResult(spoken, null)
              } else {
                dispatchVoiceResult(null, "no speech detected")
              }
            } else {
              dispatchVoiceResult(null, "cancelled")
            }
          }
        } catch (e: Exception) {
          dispatchVoiceResult(
            null,
            e.message ?: "Voice recognition is unavailable on this device",
          )
        }
      }
    }
  }
}
