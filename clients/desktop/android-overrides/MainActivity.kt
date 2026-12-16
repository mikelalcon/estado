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
  private var backPressedCallback: OnBackPressedCallback? = null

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
    registerBackPressedCallback()
  }

  private fun registerBackPressedCallback() {
    backPressedCallback?.remove()
    val callback = object : OnBackPressedCallback(true) {
      override fun handleOnBackPressed() {
        if (isBarcodeScannerActive()) {
          cancelActiveBarcodeScan()
          return
        }
        val webView = resolveWebView()
        if (webView == null) {
          performDefaultBack(this)
          return
        }
        webView.evaluateJavascript(
          "(function(){try{return !!(window.__estadoHandleBack && window.__estadoHandleBack());}catch(e){return false;}})()"
        ) { result ->
          if (result?.trim() == "true" || isFinishing || isDestroyed) {
            return@evaluateJavascript
          }
          performDefaultBack(this)
        }
      }
    }
    backPressedCallback = callback
    onBackPressedDispatcher.addCallback(this, callback)
  }

  private fun performDefaultBack(callback: OnBackPressedCallback) {
    if (!moveTaskToBack(true)) {
      callback.isEnabled = false
      onBackPressedDispatcher.onBackPressed()
      callback.isEnabled = true
    }
  }

  private fun resolveWebView(): WebView? {
    val cached = voiceWebView
    if (cached != null && cached.isAttachedToWindow) {
      return cached
    }
    return findWebView(window?.decorView) ?: cached
  }

  private fun findWebView(view: View?): WebView? {
    if (view is WebView) return view
    if (view is ViewGroup) {
      for (i in 0 until view.childCount) {
        val found = findWebView(view.getChildAt(i))
        if (found != null) return found
      }
    }
    return null
  }

  private fun isBarcodeScannerActive(): Boolean {
    return hasVisibleViewOfClass(window?.decorView, "androidx.camera.view.PreviewView")
  }

  private fun hasVisibleViewOfClass(view: View?, className: String): Boolean {
    if (view == null || view.visibility != View.VISIBLE) return false
    if (view.javaClass.name == className) return true
    if (view is ViewGroup) {
      for (i in 0 until view.childCount) {
        if (hasVisibleViewOfClass(view.getChildAt(i), className)) {
          return true
        }
      }
    }
    return false
  }

  private fun cancelActiveBarcodeScan() {
    val webView = resolveWebView() ?: return
    val js =
      "window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke('plugin:barcode-scanner|cancel').catch(function(){});"
    webView.post {
      webView.evaluateJavascript(js, null)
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
    registerBackPressedCallback()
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
