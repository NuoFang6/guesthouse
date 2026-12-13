// SPDX-License-Identifier: MIT
//
// vktri.c: windowed VK_KHR_win32_surface + zero-copy DXGI flip-model swapchain
// test. Renders an animated rotating/colored triangle for 180 frames (or until
// closed) and exits 0. Usage: vktri.exe [--direct] [frames]

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#define VK_USE_PLATFORM_WIN32_KHR
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>

#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const uint32_t tri_vs_spv[] = {
#include "tri_vert_spv.inc"
};

static const uint32_t tri_fs_spv[] = {
#include "tri_frag_spv.inc"
};

#define FN(name) static PFN_##name p##name
FN(vkGetInstanceProcAddr);
FN(vkCreateInstance);
FN(vkDestroyInstance);
FN(vkEnumeratePhysicalDevices);
FN(vkGetPhysicalDeviceProperties);
FN(vkGetPhysicalDeviceQueueFamilyProperties);
FN(vkGetPhysicalDeviceSurfaceSupportKHR);
FN(vkGetPhysicalDeviceSurfaceCapabilitiesKHR);
FN(vkGetPhysicalDeviceSurfaceFormatsKHR);
FN(vkCreateWin32SurfaceKHR);
FN(vkDestroySurfaceKHR);
FN(vkCreateDevice);
FN(vkDestroyDevice);
FN(vkGetDeviceQueue);
FN(vkCreateSwapchainKHR);
FN(vkDestroySwapchainKHR);
FN(vkGetSwapchainImagesKHR);
FN(vkAcquireNextImageKHR);
FN(vkQueuePresentKHR);
FN(vkCreateImageView);
FN(vkDestroyImageView);
FN(vkCreateRenderPass);
FN(vkDestroyRenderPass);
FN(vkCreateFramebuffer);
FN(vkDestroyFramebuffer);
FN(vkCreateShaderModule);
FN(vkDestroyShaderModule);
FN(vkCreatePipelineLayout);
FN(vkDestroyPipelineLayout);
FN(vkCreateGraphicsPipelines);
FN(vkDestroyPipeline);
FN(vkCreateCommandPool);
FN(vkDestroyCommandPool);
FN(vkAllocateCommandBuffers);
FN(vkResetCommandPool);
FN(vkBeginCommandBuffer);
FN(vkEndCommandBuffer);
FN(vkCreateSemaphore);
FN(vkDestroySemaphore);
FN(vkCreateFence);
FN(vkDestroyFence);
FN(vkWaitForFences);
FN(vkResetFences);
FN(vkQueueSubmit);
FN(vkDeviceWaitIdle);
FN(vkCmdBeginRenderPass);
FN(vkCmdEndRenderPass);
FN(vkCmdBindPipeline);
FN(vkCmdDraw);
#undef FN

static LRESULT CALLBACK
wnd_proc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp)
{
   if (msg == WM_CLOSE || msg == WM_DESTROY) {
      PostQuitMessage(0);
      return 0;
   }
   return DefWindowProcW(hwnd, msg, wp, lp);
}

static int
load_vulkan(bool force_direct)
{
   HMODULE mod = force_direct ? NULL : LoadLibraryA("vulkan-1.dll");
   if (mod) {
      pvkGetInstanceProcAddr = (PFN_vkGetInstanceProcAddr)(void *)GetProcAddress(
         mod, "vkGetInstanceProcAddr");
      if (pvkGetInstanceProcAddr)
         return 0;
   }
   mod = LoadLibraryA("ruxnvk.dll");
   if (!mod) {
      printf("FAIL: could not load vulkan-1.dll or ruxnvk.dll (err=%lu)\n",
             GetLastError());
      return -1;
   }
   typedef PFN_vkVoidFunction(VKAPI_PTR *PFN_ICD_GIPA)(VkInstance, const char *);
   pvkGetInstanceProcAddr =
      (PFN_ICD_GIPA)(void *)GetProcAddress(mod, "vk_icdGetInstanceProcAddr");
   return pvkGetInstanceProcAddr ? 0 : -1;
}

#define LOAD_INST(inst, name)                                                  \
   do {                                                                        \
      p##name = (PFN_##name)pvkGetInstanceProcAddr(inst, #name);               \
      if (!p##name) {                                                          \
         printf("FAIL: missing %s\n", #name);                                  \
         return 1;                                                             \
      }                                                                        \
   } while (0)

int
main(int argc, char **argv)
{
   bool direct = false;
   int max_frames = 180;
   for (int i = 1; i < argc; i++) {
      if (strcmp(argv[i], "--direct") == 0)
         direct = true;
      else
         max_frames = atoi(argv[i]);
   }
   if (load_vulkan(direct) != 0)
      return 1;

   WNDCLASSW wc = {
      .lpfnWndProc = wnd_proc,
      .hInstance = GetModuleHandleW(NULL),
      .lpszClassName = L"ruxnvktri",
   };
   RegisterClassW(&wc);
   RECT wr = {0, 0, 800, 600};
   AdjustWindowRect(&wr, WS_OVERLAPPEDWINDOW, FALSE);
   HWND hwnd = CreateWindowExW(0, wc.lpszClassName, L"ruxnvk zero-copy triangle",
                               WS_OVERLAPPEDWINDOW | WS_VISIBLE, 120, 80,
                               wr.right - wr.left, wr.bottom - wr.top, NULL,
                               NULL, wc.hInstance, NULL);
   if (!hwnd) {
      printf("FAIL: CreateWindowExW\n");
      return 1;
   }

   LOAD_INST(VK_NULL_HANDLE, vkCreateInstance);
   const char *inst_exts[] = {
      VK_KHR_SURFACE_EXTENSION_NAME,
      VK_KHR_WIN32_SURFACE_EXTENSION_NAME,
   };
   VkApplicationInfo app = {
      .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
      .pApplicationName = "vktri",
      .apiVersion = VK_API_VERSION_1_3,
   };
   VkInstanceCreateInfo ici = {
      .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .pApplicationInfo = &app,
      .enabledExtensionCount = 2,
      .ppEnabledExtensionNames = inst_exts,
   };
   VkInstance inst = VK_NULL_HANDLE;
   VkResult res = pvkCreateInstance(&ici, NULL, &inst);
   if (res != VK_SUCCESS) {
      printf("FAIL: vkCreateInstance=%d\n", res);
      return 1;
   }

   LOAD_INST(inst, vkDestroyInstance);
   LOAD_INST(inst, vkEnumeratePhysicalDevices);
   LOAD_INST(inst, vkGetPhysicalDeviceProperties);
   LOAD_INST(inst, vkGetPhysicalDeviceQueueFamilyProperties);
   LOAD_INST(inst, vkGetPhysicalDeviceSurfaceSupportKHR);
   LOAD_INST(inst, vkGetPhysicalDeviceSurfaceCapabilitiesKHR);
   LOAD_INST(inst, vkGetPhysicalDeviceSurfaceFormatsKHR);
   LOAD_INST(inst, vkCreateWin32SurfaceKHR);
   LOAD_INST(inst, vkDestroySurfaceKHR);
   LOAD_INST(inst, vkCreateDevice);
   LOAD_INST(inst, vkDestroyDevice);
   LOAD_INST(inst, vkGetDeviceQueue);
   LOAD_INST(inst, vkCreateSwapchainKHR);
   LOAD_INST(inst, vkDestroySwapchainKHR);
   LOAD_INST(inst, vkGetSwapchainImagesKHR);
   LOAD_INST(inst, vkAcquireNextImageKHR);
   LOAD_INST(inst, vkQueuePresentKHR);
   LOAD_INST(inst, vkCreateImageView);
   LOAD_INST(inst, vkDestroyImageView);
   LOAD_INST(inst, vkCreateRenderPass);
   LOAD_INST(inst, vkDestroyRenderPass);
   LOAD_INST(inst, vkCreateFramebuffer);
   LOAD_INST(inst, vkDestroyFramebuffer);
   LOAD_INST(inst, vkCreateShaderModule);
   LOAD_INST(inst, vkDestroyShaderModule);
   LOAD_INST(inst, vkCreatePipelineLayout);
   LOAD_INST(inst, vkDestroyPipelineLayout);
   LOAD_INST(inst, vkCreateGraphicsPipelines);
   LOAD_INST(inst, vkDestroyPipeline);
   LOAD_INST(inst, vkCreateCommandPool);
   LOAD_INST(inst, vkDestroyCommandPool);
   LOAD_INST(inst, vkAllocateCommandBuffers);
   LOAD_INST(inst, vkResetCommandPool);
   LOAD_INST(inst, vkBeginCommandBuffer);
   LOAD_INST(inst, vkEndCommandBuffer);
   LOAD_INST(inst, vkCreateSemaphore);
   LOAD_INST(inst, vkDestroySemaphore);
   LOAD_INST(inst, vkCreateFence);
   LOAD_INST(inst, vkDestroyFence);
   LOAD_INST(inst, vkWaitForFences);
   LOAD_INST(inst, vkResetFences);
   LOAD_INST(inst, vkQueueSubmit);
   LOAD_INST(inst, vkDeviceWaitIdle);
   LOAD_INST(inst, vkCmdBeginRenderPass);
   LOAD_INST(inst, vkCmdEndRenderPass);
   LOAD_INST(inst, vkCmdBindPipeline);
   LOAD_INST(inst, vkCmdDraw);

   VkWin32SurfaceCreateInfoKHR wsci = {
      .sType = VK_STRUCTURE_TYPE_WIN32_SURFACE_CREATE_INFO_KHR,
      .hinstance = wc.hInstance,
      .hwnd = hwnd,
   };
   VkSurfaceKHR surface = VK_NULL_HANDLE;
   res = pvkCreateWin32SurfaceKHR(inst, &wsci, NULL, &surface);
   if (res != VK_SUCCESS) {
      printf("FAIL: vkCreateWin32SurfaceKHR=%d\n", res);
      return 1;
   }

   uint32_t dev_count = 0;
   pvkEnumeratePhysicalDevices(inst, &dev_count, NULL);
   VkPhysicalDevice *pdevs = calloc(dev_count, sizeof(*pdevs));
   pvkEnumeratePhysicalDevices(inst, &dev_count, pdevs);
   VkPhysicalDevice pdev = pdevs[0];
   for (uint32_t i = 0; i < dev_count; i++) {
      VkPhysicalDeviceProperties p;
      pvkGetPhysicalDeviceProperties(pdevs[i], &p);
      // KosmicKrisp answers with the vendor of the Mac's GPU.
      if (p.vendorID == 0x106bu) {
         pdev = pdevs[i];
         break;
      }
   }

   VkBool32 supported = VK_FALSE;
   pvkGetPhysicalDeviceSurfaceSupportKHR(pdev, 0, surface, &supported);
   VkSurfaceCapabilitiesKHR caps;
   pvkGetPhysicalDeviceSurfaceCapabilitiesKHR(pdev, surface, &caps);
   printf("surface: supported=%u minImages=%u maxImages=%u extent=%ux%u\n",
          supported, caps.minImageCount, caps.maxImageCount,
          caps.currentExtent.width, caps.currentExtent.height);

   const char *dev_exts[] = {VK_KHR_SWAPCHAIN_EXTENSION_NAME};
   float prio = 1.0f;
   VkDeviceQueueCreateInfo qci = {
      .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex = 0,
      .queueCount = 1,
      .pQueuePriorities = &prio,
   };
   VkDeviceCreateInfo dci = {
      .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
      .queueCreateInfoCount = 1,
      .pQueueCreateInfos = &qci,
      .enabledExtensionCount = 1,
      .ppEnabledExtensionNames = dev_exts,
   };
   VkDevice dev = VK_NULL_HANDLE;
   res = pvkCreateDevice(pdev, &dci, NULL, &dev);
   if (res != VK_SUCCESS) {
      printf("FAIL: vkCreateDevice=%d\n", res);
      return 1;
   }
   VkQueue queue = VK_NULL_HANDLE;
   pvkGetDeviceQueue(dev, 0, 0, &queue);

   VkSwapchainCreateInfoKHR scci = {
      .sType = VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
      .surface = surface,
      .minImageCount = caps.minImageCount >= 2 ? caps.minImageCount : 2,
      .imageFormat = VK_FORMAT_B8G8R8A8_UNORM,
      .imageColorSpace = VK_COLOR_SPACE_SRGB_NONLINEAR_KHR,
      .imageExtent = caps.currentExtent,
      .imageArrayLayers = 1,
      .imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
      .imageSharingMode = VK_SHARING_MODE_EXCLUSIVE,
      .preTransform = VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR,
      .compositeAlpha = VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR,
      .presentMode = VK_PRESENT_MODE_FIFO_KHR,
      .clipped = VK_TRUE,
   };
   VkSwapchainKHR sc = VK_NULL_HANDLE;
   res = pvkCreateSwapchainKHR(dev, &scci, NULL, &sc);
   if (res != VK_SUCCESS) {
      printf("FAIL: vkCreateSwapchainKHR=%d\n", res);
      return 1;
   }

   uint32_t img_count = 0;
   pvkGetSwapchainImagesKHR(dev, sc, &img_count, NULL);
   VkImage *imgs = calloc(img_count, sizeof(VkImage));
   pvkGetSwapchainImagesKHR(dev, sc, &img_count, imgs);
   printf("swapchain created: %u images (%ux%u)\n", img_count,
          caps.currentExtent.width, caps.currentExtent.height);

   VkAttachmentDescription att = {
      .format = VK_FORMAT_B8G8R8A8_UNORM,
      .samples = VK_SAMPLE_COUNT_1_BIT,
      .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
      .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
      .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
      .finalLayout = VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
   };
   VkAttachmentReference ref = {0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
   VkSubpassDescription sub = {
      .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
      .colorAttachmentCount = 1,
      .pColorAttachments = &ref,
   };
   VkRenderPass rp = VK_NULL_HANDLE;
   pvkCreateRenderPass(dev,
                       &(VkRenderPassCreateInfo){
                          .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
                          .attachmentCount = 1,
                          .pAttachments = &att,
                          .subpassCount = 1,
                          .pSubpasses = &sub,
                       },
                       NULL, &rp);

   VkImageView *ivs = calloc(img_count, sizeof(VkImageView));
   VkFramebuffer *fbs = calloc(img_count, sizeof(VkFramebuffer));
   for (uint32_t i = 0; i < img_count; i++) {
      pvkCreateImageView(
         dev,
         &(VkImageViewCreateInfo){
            .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            .image = imgs[i],
            .viewType = VK_IMAGE_VIEW_TYPE_2D,
            .format = VK_FORMAT_B8G8R8A8_UNORM,
            .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1},
         },
         NULL, &ivs[i]);
      pvkCreateFramebuffer(
         dev,
         &(VkFramebufferCreateInfo){
            .sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
            .renderPass = rp,
            .attachmentCount = 1,
            .pAttachments = &ivs[i],
            .width = caps.currentExtent.width,
            .height = caps.currentExtent.height,
            .layers = 1,
         },
         NULL, &fbs[i]);
   }

   VkShaderModule vs = VK_NULL_HANDLE, fs = VK_NULL_HANDLE;
   pvkCreateShaderModule(
      dev,
      &(VkShaderModuleCreateInfo){
         .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
         .codeSize = sizeof(tri_vs_spv),
         .pCode = tri_vs_spv,
      },
      NULL, &vs);
   pvkCreateShaderModule(
      dev,
      &(VkShaderModuleCreateInfo){
         .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
         .codeSize = sizeof(tri_fs_spv),
         .pCode = tri_fs_spv,
      },
      NULL, &fs);
   VkPipelineLayout pl = VK_NULL_HANDLE;
   pvkCreatePipelineLayout(
      dev,
      &(VkPipelineLayoutCreateInfo){
         .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
      },
      NULL, &pl);
   VkPipelineShaderStageCreateInfo stages[2] = {
      {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
       .stage = VK_SHADER_STAGE_VERTEX_BIT,
       .module = vs,
       .pName = "main"},
      {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
       .stage = VK_SHADER_STAGE_FRAGMENT_BIT,
       .module = fs,
       .pName = "main"},
   };
   VkViewport vp = {0, 0, (float)caps.currentExtent.width,
                    (float)caps.currentExtent.height, 0, 1};
   VkRect2D scissor = {{0, 0}, caps.currentExtent};
   VkPipelineColorBlendAttachmentState cba = {.colorWriteMask = 0xFu};
   VkPipeline pipe = VK_NULL_HANDLE;
   pvkCreateGraphicsPipelines(
      dev, VK_NULL_HANDLE, 1,
      &(VkGraphicsPipelineCreateInfo){
         .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
         .stageCount = 2,
         .pStages = stages,
         .pVertexInputState = &(VkPipelineVertexInputStateCreateInfo){
            .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO},
         .pInputAssemblyState = &(VkPipelineInputAssemblyStateCreateInfo){
            .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
            .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST},
         .pViewportState = &(VkPipelineViewportStateCreateInfo){
            .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
            .viewportCount = 1,
            .pViewports = &vp,
            .scissorCount = 1,
            .pScissors = &scissor},
         .pRasterizationState = &(VkPipelineRasterizationStateCreateInfo){
            .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
            .polygonMode = VK_POLYGON_MODE_FILL,
            .cullMode = VK_CULL_MODE_NONE,
            .lineWidth = 1.0f},
         .pMultisampleState = &(VkPipelineMultisampleStateCreateInfo){
            .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
            .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT},
         .pColorBlendState = &(VkPipelineColorBlendStateCreateInfo){
            .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
            .attachmentCount = 1,
            .pAttachments = &cba},
         .layout = pl,
         .renderPass = rp,
      },
      NULL, &pipe);

   VkCommandPool cp = VK_NULL_HANDLE;
   pvkCreateCommandPool(
      dev,
      &(VkCommandPoolCreateInfo){
         .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
         .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
      },
      NULL, &cp);
   VkCommandBuffer cb = VK_NULL_HANDLE;
   pvkAllocateCommandBuffers(
      dev,
      &(VkCommandBufferAllocateInfo){
         .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
         .commandPool = cp,
         .commandBufferCount = 1,
      },
      &cb);

   VkSemaphore sem_acq = VK_NULL_HANDLE, sem_ren = VK_NULL_HANDLE;
   VkFence fence = VK_NULL_HANDLE;
   pvkCreateSemaphore(
      dev, &(VkSemaphoreCreateInfo){.sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO},
      NULL, &sem_acq);
   pvkCreateSemaphore(
      dev, &(VkSemaphoreCreateInfo){.sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO},
      NULL, &sem_ren);
   pvkCreateFence(dev, &(VkFenceCreateInfo){.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
                                            .flags = VK_FENCE_CREATE_SIGNALED_BIT},
                  NULL, &fence);

   int frames = 0;
   MSG msg;
   while (frames < max_frames) {
      while (PeekMessageW(&msg, NULL, 0, 0, PM_REMOVE)) {
         if (msg.message == WM_QUIT)
            goto done;
         TranslateMessage(&msg);
         DispatchMessageW(&msg);
      }
      pvkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX);
      pvkResetFences(dev, 1, &fence);

      uint32_t idx = 0;
      res = pvkAcquireNextImageKHR(dev, sc, UINT64_MAX, sem_acq, VK_NULL_HANDLE,
                                   &idx);
      if (res != VK_SUCCESS && res != VK_SUBOPTIMAL_KHR) {
         printf("FAIL: vkAcquireNextImageKHR=%d\n", res);
         return 1;
      }

      pvkResetCommandPool(dev, cp, 0);
      pvkBeginCommandBuffer(cb, &(VkCommandBufferBeginInfo){
                                   .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO});
      VkClearValue clr = {.color = {.float32 = {0.06f, 0.12f, 0.22f, 1.0f}}};
      pvkCmdBeginRenderPass(cb,
                            &(VkRenderPassBeginInfo){
                               .sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                               .renderPass = rp,
                               .framebuffer = fbs[idx],
                               .renderArea = {{0, 0}, caps.currentExtent},
                               .clearValueCount = 1,
                               .pClearValues = &clr,
                            },
                            VK_SUBPASS_CONTENTS_INLINE);
      pvkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
      pvkCmdDraw(cb, 3, 1, 0, 0);
      pvkCmdEndRenderPass(cb);
      pvkEndCommandBuffer(cb);

      VkPipelineStageFlags stage = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;
      res = pvkQueueSubmit(queue, 1,
                           &(VkSubmitInfo){
                              .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
                              .waitSemaphoreCount = 1,
                              .pWaitSemaphores = &sem_acq,
                              .pWaitDstStageMask = &stage,
                              .commandBufferCount = 1,
                              .pCommandBuffers = &cb,
                              .signalSemaphoreCount = 1,
                              .pSignalSemaphores = &sem_ren,
                           },
                           fence);
      if (res != VK_SUCCESS) {
         printf("FAIL: vkQueueSubmit=%d\n", res);
         return 1;
      }
      res = pvkQueuePresentKHR(queue,
                               &(VkPresentInfoKHR){
                                  .sType = VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
                                  .waitSemaphoreCount = 1,
                                  .pWaitSemaphores = &sem_ren,
                                  .swapchainCount = 1,
                                  .pSwapchains = &sc,
                                  .pImageIndices = &idx,
                               });
      if (res != VK_SUCCESS && res != VK_SUBOPTIMAL_KHR) {
         printf("FAIL: vkQueuePresentKHR=%d\n", res);
         return 1;
      }
      frames++;
   }

done:
   pvkDeviceWaitIdle(dev);
   printf("PASS: vktri presented %d frames zero-copy!\n", frames);
   pvkDestroyFence(dev, fence, NULL);
   pvkDestroySemaphore(dev, sem_acq, NULL);
   pvkDestroySemaphore(dev, sem_ren, NULL);
   pvkDestroyCommandPool(dev, cp, NULL);
   pvkDestroyPipeline(dev, pipe, NULL);
   pvkDestroyPipelineLayout(dev, pl, NULL);
   pvkDestroyShaderModule(dev, vs, NULL);
   pvkDestroyShaderModule(dev, fs, NULL);
   for (uint32_t i = 0; i < img_count; i++) {
      pvkDestroyFramebuffer(dev, fbs[i], NULL);
      pvkDestroyImageView(dev, ivs[i], NULL);
   }
   pvkDestroyRenderPass(dev, rp, NULL);
   pvkDestroySwapchainKHR(dev, sc, NULL);
   pvkDestroyDevice(dev, NULL);
   pvkDestroySurfaceKHR(inst, surface, NULL);
   pvkDestroyInstance(inst, NULL);
   DestroyWindow(hwnd);
   free(imgs);
   free(ivs);
   free(fbs);
   free(pdevs);
   return 0;
}
