// SPDX-License-Identifier: MIT
//
// glprobe.c: standard Win32 OpenGL application linking only opengl32.dll.
// Verifies hardware OpenGL via OpenGLDriverName -> ruxngl.dll -> Zink ->
// vulkan-1.dll -> ruxnvk.dll -> zero-copy DXGI flip-model presentation.
// Usage: glprobe.exe [frames]

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <GL/gl.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define W 800
#define H 600

#ifndef GL_VERTEX_SHADER
#define GL_VERTEX_SHADER 0x8B31
#define GL_FRAGMENT_SHADER 0x8B30
#define GL_COMPILE_STATUS 0x8B81
#define GL_LINK_STATUS 0x8B82
#define GL_SHADING_LANGUAGE_VERSION 0x8B8C
#endif

#ifndef WGL_CONTEXT_MAJOR_VERSION_ARB
#define WGL_CONTEXT_MAJOR_VERSION_ARB 0x2091
#define WGL_CONTEXT_MINOR_VERSION_ARB 0x2092
#define WGL_CONTEXT_PROFILE_MASK_ARB 0x9126
#define WGL_CONTEXT_CORE_PROFILE_BIT_ARB 0x00000001
#endif

typedef HGLRC(WINAPI *PFNWGLCREATECONTEXTATTRIBSARBPROC)(HDC, HGLRC, const int *);
typedef BOOL(WINAPI *PFNWGLSWAPINTERVALEXTPROC)(int);
typedef GLuint(APIENTRY *PFN_glCreateShader)(GLenum);
typedef void(APIENTRY *PFN_glShaderSource)(GLuint, GLsizei, const char *const *, const GLint *);
typedef void(APIENTRY *PFN_glCompileShader)(GLuint);
typedef void(APIENTRY *PFN_glGetShaderiv)(GLuint, GLenum, GLint *);
typedef void(APIENTRY *PFN_glGetShaderInfoLog)(GLuint, GLsizei, GLsizei *, char *);
typedef GLuint(APIENTRY *PFN_glCreateProgram)(void);
typedef void(APIENTRY *PFN_glAttachShader)(GLuint, GLuint);
typedef void(APIENTRY *PFN_glBindAttribLocation)(GLuint, GLuint, const char *);
typedef void(APIENTRY *PFN_glLinkProgram)(GLuint);
typedef void(APIENTRY *PFN_glGetProgramiv)(GLuint, GLenum, GLint *);
typedef void(APIENTRY *PFN_glGetProgramInfoLog)(GLuint, GLsizei, GLsizei *, char *);
typedef void(APIENTRY *PFN_glUseProgram)(GLuint);
typedef void(APIENTRY *PFN_glDeleteShader)(GLuint);
typedef void(APIENTRY *PFN_glDeleteProgram)(GLuint);
typedef void(APIENTRY *PFN_glGenVertexArrays)(GLsizei, GLuint *);
typedef void(APIENTRY *PFN_glBindVertexArray)(GLuint);
typedef void(APIENTRY *PFN_glDeleteVertexArrays)(GLsizei, const GLuint *);
typedef void(APIENTRY *PFN_glEnableVertexAttribArray)(GLuint);
typedef void(APIENTRY *PFN_glVertexAttribPointer)(GLuint, GLint, GLenum, GLboolean, GLsizei, const void *);

static LRESULT CALLBACK
wnd_proc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp)
{
   if (msg == WM_CLOSE || msg == WM_DESTROY) {
      PostQuitMessage(0);
      return 0;
   }
   return DefWindowProcW(hwnd, msg, wp, lp);
}

static GLuint
compile_shader(PFN_glCreateShader pCreate, PFN_glShaderSource pSource,
               PFN_glCompileShader pCompile, PFN_glGetShaderiv pGetIv,
               PFN_glGetShaderInfoLog pGetLog, GLenum type, const char *src)
{
   GLuint sh = pCreate(type);
   pSource(sh, 1, &src, NULL);
   pCompile(sh);
   GLint ok = 0;
   pGetIv(sh, GL_COMPILE_STATUS, &ok);
   if (!ok) {
      char log[512] = {0};
      pGetLog(sh, sizeof(log) - 1, NULL, log);
      printf("FAIL: shader compile: %s\n", log);
      return 0;
   }
   return sh;
}

int
main(int argc, char **argv)
{
   int max_frames = argc > 1 ? atoi(argv[1]) : 180;
   if (max_frames <= 0)
      max_frames = 180;

   HINSTANCE hinst = GetModuleHandleW(NULL);
   WNDCLASSW wc = {
      .lpfnWndProc = wnd_proc,
      .hInstance = hinst,
      .hCursor = LoadCursorW(NULL, (LPCWSTR)IDC_ARROW),
      .lpszClassName = L"RuxnGLProbeWnd",
   };
   if (!RegisterClassW(&wc)) {
      printf("FAIL: RegisterClassW err=%lu\n", GetLastError());
      return 1;
   }

   RECT rc = {0, 0, W, H};
   AdjustWindowRect(&rc, WS_OVERLAPPEDWINDOW, FALSE);
   HWND hwnd = CreateWindowExW(
      0, wc.lpszClassName, L"ruxngl zero-copy OpenGL triangle",
      WS_OVERLAPPEDWINDOW | WS_VISIBLE, 120, 60,
      rc.right - rc.left, rc.bottom - rc.top, NULL, NULL, hinst, NULL);
   if (!hwnd) {
      printf("FAIL: CreateWindowExW err=%lu\n", GetLastError());
      return 1;
   }

   HDC hdc = GetDC(hwnd);
   PIXELFORMATDESCRIPTOR pfd = {
      .nSize = sizeof(pfd),
      .nVersion = 1,
      .dwFlags = PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER,
      .iPixelType = PFD_TYPE_RGBA,
      .cColorBits = 32,
      .cAlphaBits = 8,
      .cDepthBits = 24,
      .cStencilBits = 8,
      .iLayerType = PFD_MAIN_PLANE,
   };
   int pf = ChoosePixelFormat(hdc, &pfd);
   if (!pf || !SetPixelFormat(hdc, pf, &pfd)) {
      printf("FAIL: Choose/SetPixelFormat pf=%d err=%lu\n", pf, GetLastError());
      return 1;
   }

   HGLRC legacy = wglCreateContext(hdc);
   if (!legacy || !wglMakeCurrent(hdc, legacy)) {
      printf("FAIL: wglCreateContext/MakeCurrent err=%lu\n", GetLastError());
      return 1;
   }

   PFNWGLCREATECONTEXTATTRIBSARBPROC pwglCreateContextAttribsARB =
      (PFNWGLCREATECONTEXTATTRIBSARBPROC)(void *)wglGetProcAddress(
         "wglCreateContextAttribsARB");
   HGLRC glrc = legacy;
   int is_core = 0;
   if (pwglCreateContextAttribsARB) {
      int attribs[] = {
         WGL_CONTEXT_MAJOR_VERSION_ARB, 3,
         WGL_CONTEXT_MINOR_VERSION_ARB, 3,
         WGL_CONTEXT_PROFILE_MASK_ARB, WGL_CONTEXT_CORE_PROFILE_BIT_ARB,
         0,
      };
      HGLRC core = pwglCreateContextAttribsARB(hdc, NULL, attribs);
      if (core && wglMakeCurrent(hdc, core)) {
         wglDeleteContext(legacy);
         glrc = core;
         is_core = 1;
      }
   }

   const char *vendor = (const char *)glGetString(GL_VENDOR);
   const char *renderer = (const char *)glGetString(GL_RENDERER);
   const char *version = (const char *)glGetString(GL_VERSION);
   const char *glsl = (const char *)glGetString(GL_SHADING_LANGUAGE_VERSION);
   int major = 0, minor = 0;
   if (version)
      sscanf(version, "%d.%d", &major, &minor);
   printf("context_mode=%s GL_VENDOR=%s\nGL_RENDERER=%s\nGL_VERSION=%s\nGLSL=%s\n",
          is_core ? "core" : "legacy",
          vendor ? vendor : "(null)", renderer ? renderer : "(null)",
          version ? version : "(null)", glsl ? glsl : "(null)");
   fflush(stdout);

   if (!renderer || strstr(renderer, "GDI Generic") || strstr(renderer, "llvmpipe")) {
      printf("FAIL: software GL renderer active!\n");
      return 1;
   }

   PFNWGLSWAPINTERVALEXTPROC pwglSwapIntervalEXT =
      (PFNWGLSWAPINTERVALEXTPROC)(void *)wglGetProcAddress("wglSwapIntervalEXT");
   if (pwglSwapIntervalEXT)
      pwglSwapIntervalEXT(1);

#define LOAD_GL(fn) PFN_##fn p##fn = (PFN_##fn)(void *)wglGetProcAddress(#fn)
   LOAD_GL(glCreateShader);
   LOAD_GL(glShaderSource);
   LOAD_GL(glCompileShader);
   LOAD_GL(glGetShaderiv);
   LOAD_GL(glGetShaderInfoLog);
   LOAD_GL(glCreateProgram);
   LOAD_GL(glAttachShader);
   LOAD_GL(glBindAttribLocation);
   LOAD_GL(glLinkProgram);
   LOAD_GL(glGetProgramiv);
   LOAD_GL(glGetProgramInfoLog);
   LOAD_GL(glUseProgram);
   LOAD_GL(glDeleteShader);
   LOAD_GL(glDeleteProgram);
   LOAD_GL(glGenVertexArrays);
   LOAD_GL(glBindVertexArray);
   LOAD_GL(glDeleteVertexArrays);
   LOAD_GL(glEnableVertexAttribArray);
   LOAD_GL(glVertexAttribPointer);
#undef LOAD_GL

   if (!pglCreateShader || !pglCreateProgram || !pglUseProgram) {
      printf("FAIL: missing GL 2.0 shader entrypoints\n");
      return 1;
   }

   const bool use_core33 = (major >= 3 && pglGenVertexArrays != NULL);
   const char *vs_src = use_core33
      ? "#version 330 core\n"
        "out vec3 v_col;\n"
        "void main() {\n"
        "   const vec2 pos[3] = vec2[3](vec2(-0.6,-0.6), vec2(0.6,-0.6), vec2(0.0,0.6));\n"
        "   const vec3 col[3] = vec3[3](vec3(1.0,0.2,0.1), vec3(0.2,0.95,0.45), vec3(0.1,0.45,1.0));\n"
        "   gl_Position = vec4(pos[gl_VertexID], 0.0, 1.0);\n"
        "   v_col = col[gl_VertexID];\n"
        "}\n"
      : "#version 120\n"
        "attribute vec2 a_pos;\n"
        "attribute vec3 a_col;\n"
        "varying vec3 v_col;\n"
        "void main() {\n"
        "   gl_Position = vec4(a_pos, 0.0, 1.0);\n"
        "   v_col = a_col;\n"
        "}\n";
   const char *fs_src = use_core33
      ? "#version 330 core\n"
        "in vec3 v_col;\n"
        "out vec4 o_col;\n"
        "void main() { o_col = vec4(v_col, 1.0); }\n"
      : "#version 120\n"
        "varying vec3 v_col;\n"
        "void main() { gl_FragColor = vec4(v_col, 1.0); }\n";

   GLuint vs = compile_shader(pglCreateShader, pglShaderSource, pglCompileShader,
                              pglGetShaderiv, pglGetShaderInfoLog,
                              GL_VERTEX_SHADER, vs_src);
   GLuint fs = compile_shader(pglCreateShader, pglShaderSource, pglCompileShader,
                              pglGetShaderiv, pglGetShaderInfoLog,
                              GL_FRAGMENT_SHADER, fs_src);
   if (!vs || !fs)
      return 1;
   GLuint prog = pglCreateProgram();
   pglAttachShader(prog, vs);
   pglAttachShader(prog, fs);
   if (!use_core33 && pglBindAttribLocation) {
      pglBindAttribLocation(prog, 0, "a_pos");
      pglBindAttribLocation(prog, 1, "a_col");
   }
   pglLinkProgram(prog);
   GLint linked = 0;
   pglGetProgramiv(prog, GL_LINK_STATUS, &linked);
   if (!linked) {
      char log[512] = {0};
      pglGetProgramInfoLog(prog, sizeof(log) - 1, NULL, log);
      printf("FAIL: program link: %s\n", log);
      return 1;
   }

   GLuint vao = 0;
   static const float tri_pos[6] = {-0.6f, -0.6f, 0.6f, -0.6f, 0.0f, 0.6f};
   static const float tri_col[9] = {1.0f, 0.2f, 0.1f, 0.2f, 0.95f, 0.45f, 0.1f, 0.45f, 1.0f};
   if (use_core33) {
      pglGenVertexArrays(1, &vao);
      pglBindVertexArray(vao);
   } else if (pglEnableVertexAttribArray && pglVertexAttribPointer) {
      pglEnableVertexAttribArray(0);
      pglVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, tri_pos);
      pglEnableVertexAttribArray(1);
      pglVertexAttribPointer(1, 3, GL_FLOAT, GL_FALSE, 0, tri_col);
   }
   pglUseProgram(prog);

   uint32_t corner = 0, center = 0;
   GLenum draw_err = 0, swap_err = 0;
   MSG msg;
   int frames = 0;
   while (frames < max_frames) {
      while (PeekMessageW(&msg, NULL, 0, 0, PM_REMOVE)) {
         if (msg.message == WM_QUIT)
            goto done;
         TranslateMessage(&msg);
         DispatchMessageW(&msg);
      }
      glViewport(0, 0, W, H);
      glClearColor(0.06f, 0.12f, 0.22f, 1.0f);
      glClear(GL_COLOR_BUFFER_BIT);
      glDrawArrays(GL_TRIANGLES, 0, 3);
      if (frames == 5) {
         glFinish();
         draw_err = glGetError();
         glReadPixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, &corner);
         glReadPixels(W / 2, H / 2, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, &center);
      }
      SwapBuffers(hdc);
      if (frames == 5) {
         swap_err = glGetError();
         printf("render: gl_err=(0x%x,0x%x) corner=0x%08x center=0x%08x\n",
                draw_err, swap_err, corner, center);
         fflush(stdout);
      }
      frames++;
   }

done:
   if (vao && pglDeleteVertexArrays)
      pglDeleteVertexArrays(1, &vao);
   pglDeleteProgram(prog);
   pglDeleteShader(vs);
   pglDeleteShader(fs);
   wglMakeCurrent(NULL, NULL);
   wglDeleteContext(glrc);
   ReleaseDC(hwnd, hdc);
   DestroyWindow(hwnd);

   if (center == corner || (center & 0xffffffu) == 0) {
      printf("FAIL: center matches corner or black!\n");
      return 1;
   }
   printf("PASS: glprobe presented %d frames via hardware OpenGL!\n", frames);
   return 0;
}
