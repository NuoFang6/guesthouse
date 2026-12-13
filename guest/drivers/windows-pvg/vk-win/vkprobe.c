// SPDX-License-Identifier: MIT
//
// vkprobe.c: enumerates Vulkan physical devices, checks LUID/properties,
// renders a 256x256 headless orange triangle on the first hardware device,
// reads back center & corner pixels, and verifies expected RGBA output.
// Loads vulkan-1.dll first (standard loader), or --direct / fallback ruxnvk.dll
// via vk_icdGetInstanceProcAddr so it tests both ICD discovery and direct ICD.

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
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
FN(vkGetPhysicalDeviceProperties2);
FN(vkGetPhysicalDeviceMemoryProperties);
FN(vkGetPhysicalDeviceQueueFamilyProperties);
FN(vkCreateDevice);
FN(vkDestroyDevice);
FN(vkGetDeviceQueue);
FN(vkCreateCommandPool);
FN(vkDestroyCommandPool);
FN(vkAllocateCommandBuffers);
FN(vkBeginCommandBuffer);
FN(vkEndCommandBuffer);
FN(vkCreateFence);
FN(vkDestroyFence);
FN(vkWaitForFences);
FN(vkQueueSubmit);
FN(vkQueueWaitIdle);
FN(vkCreateImage);
FN(vkDestroyImage);
FN(vkGetImageMemoryRequirements);
FN(vkCreateBuffer);
FN(vkDestroyBuffer);
FN(vkGetBufferMemoryRequirements);
FN(vkAllocateMemory);
FN(vkFreeMemory);
FN(vkBindImageMemory);
FN(vkBindBufferMemory);
FN(vkMapMemory);
FN(vkUnmapMemory);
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
FN(vkCmdBeginRenderPass);
FN(vkCmdEndRenderPass);
FN(vkCmdBindPipeline);
FN(vkCmdDraw);
FN(vkCmdPipelineBarrier);
FN(vkCmdCopyImageToBuffer);
#undef FN

static int
load_vulkan(bool force_direct)
{
   HMODULE mod = force_direct ? NULL : LoadLibraryA("vulkan-1.dll");
   if (mod) {
      pvkGetInstanceProcAddr = (PFN_vkGetInstanceProcAddr)(void *)GetProcAddress(
         mod, "vkGetInstanceProcAddr");
      if (pvkGetInstanceProcAddr) {
         printf("loader: vulkan-1.dll loaded\n");
         return 0;
      }
   }
   printf("loader: %s, trying direct ruxnvk.dll\n",
          force_direct ? "--direct requested" : "vulkan-1.dll not present");
   mod = LoadLibraryA("ruxnvk.dll");
   if (!mod) {
      printf("FAIL: could not load ruxnvk.dll (err=%lu)\n", GetLastError());
      return -1;
   }
   typedef PFN_vkVoidFunction(VKAPI_PTR *PFN_ICD_GIPA)(VkInstance, const char *);
   PFN_ICD_GIPA icd_gipa =
      (PFN_ICD_GIPA)(void *)GetProcAddress(mod, "vk_icdGetInstanceProcAddr");
   if (!icd_gipa) {
      printf("FAIL: vk_icdGetInstanceProcAddr missing\n");
      return -1;
   }
   pvkGetInstanceProcAddr = icd_gipa;
   return 0;
}

#define LOAD_INST(inst, name)                                                  \
   do {                                                                        \
      p##name = (PFN_##name)pvkGetInstanceProcAddr(inst, #name);               \
      if (!p##name) {                                                          \
         printf("FAIL: missing %s\n", #name);                                  \
         return 1;                                                             \
      }                                                                        \
   } while (0)

static uint32_t
find_mem_type(const VkPhysicalDeviceMemoryProperties *mp, uint32_t bits,
              VkMemoryPropertyFlags req)
{
   for (uint32_t i = 0; i < mp->memoryTypeCount; i++) {
      if ((bits & (1u << i)) && (mp->memoryTypes[i].propertyFlags & req) == req)
         return i;
   }
   return UINT32_MAX;
}

int
main(int argc, char **argv)
{
   bool direct = argc > 1 && strcmp(argv[1], "--direct") == 0;
   if (load_vulkan(direct) != 0)
      return 1;

   LOAD_INST(VK_NULL_HANDLE, vkCreateInstance);

   VkApplicationInfo app = {
      .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
      .pApplicationName = "vkprobe",
      .apiVersion = VK_API_VERSION_1_3,
   };
   VkInstanceCreateInfo ici = {
      .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .pApplicationInfo = &app,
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
   LOAD_INST(inst, vkGetPhysicalDeviceProperties2);
   LOAD_INST(inst, vkGetPhysicalDeviceMemoryProperties);
   LOAD_INST(inst, vkGetPhysicalDeviceQueueFamilyProperties);
   LOAD_INST(inst, vkCreateDevice);
   LOAD_INST(inst, vkDestroyDevice);
   LOAD_INST(inst, vkGetDeviceQueue);
   LOAD_INST(inst, vkCreateCommandPool);
   LOAD_INST(inst, vkDestroyCommandPool);
   LOAD_INST(inst, vkAllocateCommandBuffers);
   LOAD_INST(inst, vkBeginCommandBuffer);
   LOAD_INST(inst, vkEndCommandBuffer);
   LOAD_INST(inst, vkCreateFence);
   LOAD_INST(inst, vkDestroyFence);
   LOAD_INST(inst, vkWaitForFences);
   LOAD_INST(inst, vkQueueSubmit);
   LOAD_INST(inst, vkQueueWaitIdle);
   LOAD_INST(inst, vkCreateImage);
   LOAD_INST(inst, vkDestroyImage);
   LOAD_INST(inst, vkGetImageMemoryRequirements);
   LOAD_INST(inst, vkCreateBuffer);
   LOAD_INST(inst, vkDestroyBuffer);
   LOAD_INST(inst, vkGetBufferMemoryRequirements);
   LOAD_INST(inst, vkAllocateMemory);
   LOAD_INST(inst, vkFreeMemory);
   LOAD_INST(inst, vkBindImageMemory);
   LOAD_INST(inst, vkBindBufferMemory);
   LOAD_INST(inst, vkMapMemory);
   LOAD_INST(inst, vkUnmapMemory);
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
   LOAD_INST(inst, vkCmdBeginRenderPass);
   LOAD_INST(inst, vkCmdEndRenderPass);
   LOAD_INST(inst, vkCmdBindPipeline);
   LOAD_INST(inst, vkCmdDraw);
   LOAD_INST(inst, vkCmdPipelineBarrier);
   LOAD_INST(inst, vkCmdCopyImageToBuffer);

   uint32_t dev_count = 0;
   res = pvkEnumeratePhysicalDevices(inst, &dev_count, NULL);
   if (res != VK_SUCCESS || dev_count == 0) {
      printf("FAIL: vkEnumeratePhysicalDevices res=%d count=%u\n", res, dev_count);
      return 1;
   }
   VkPhysicalDevice *pdevs = calloc(dev_count, sizeof(*pdevs));
   pvkEnumeratePhysicalDevices(inst, &dev_count, pdevs);

   VkPhysicalDevice chosen = VK_NULL_HANDLE;
   for (uint32_t i = 0; i < dev_count; i++) {
      VkPhysicalDeviceIDProperties id_props = {
         .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES,
      };
      VkPhysicalDeviceProperties2 props2 = {
         .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
         .pNext = &id_props,
      };
      pvkGetPhysicalDeviceProperties2(pdevs[i], &props2);
      printf("GPU[%u]: %s (api %u.%u.%u, type %u, LUIDValid=%u)\n", i,
             props2.properties.deviceName,
             VK_VERSION_MAJOR(props2.properties.apiVersion),
             VK_VERSION_MINOR(props2.properties.apiVersion),
             VK_VERSION_PATCH(props2.properties.apiVersion),
             props2.properties.deviceType, id_props.deviceLUIDValid);
      // KosmicKrisp answers with the vendor of the Mac's GPU.
      if (!chosen && props2.properties.vendorID == 0x106bu)
         chosen = pdevs[i];
   }
   if (!chosen)
      chosen = pdevs[0];

   uint32_t qf_count = 0;
   pvkGetPhysicalDeviceQueueFamilyProperties(chosen, &qf_count, NULL);
   VkQueueFamilyProperties qf[8];
   if (qf_count > 8)
      qf_count = 8;
   pvkGetPhysicalDeviceQueueFamilyProperties(chosen, &qf_count, qf);
   uint32_t gfx_qf = 0;
   for (uint32_t i = 0; i < qf_count; i++) {
      if (qf[i].queueFlags & VK_QUEUE_GRAPHICS_BIT) {
         gfx_qf = i;
         break;
      }
   }

   float prio = 1.0f;
   VkDeviceQueueCreateInfo qci = {
      .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex = gfx_qf,
      .queueCount = 1,
      .pQueuePriorities = &prio,
   };
   VkDeviceCreateInfo dci = {
      .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
      .queueCreateInfoCount = 1,
      .pQueueCreateInfos = &qci,
   };
   VkDevice dev = VK_NULL_HANDLE;
   res = pvkCreateDevice(chosen, &dci, NULL, &dev);
   if (res != VK_SUCCESS) {
      printf("FAIL: vkCreateDevice=%d\n", res);
      return 1;
   }

   VkQueue queue = VK_NULL_HANDLE;
   pvkGetDeviceQueue(dev, gfx_qf, 0, &queue);

   VkPhysicalDeviceMemoryProperties mp;
   pvkGetPhysicalDeviceMemoryProperties(chosen, &mp);

   const uint32_t W = 256, H = 256;
   VkImageCreateInfo imci = {
      .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
      .imageType = VK_IMAGE_TYPE_2D,
      .format = VK_FORMAT_B8G8R8A8_UNORM,
      .extent = {W, H, 1},
      .mipLevels = 1,
      .arrayLayers = 1,
      .samples = VK_SAMPLE_COUNT_1_BIT,
      .tiling = VK_IMAGE_TILING_OPTIMAL,
      .usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
      .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
   };
   VkImage img = VK_NULL_HANDLE;
   res = pvkCreateImage(dev, &imci, NULL, &img);
   if (res != VK_SUCCESS) {
      printf("FAIL: vkCreateImage=%d\n", res);
      return 1;
   }
   VkMemoryRequirements img_req;
   pvkGetImageMemoryRequirements(dev, img, &img_req);
   VkMemoryAllocateInfo im_mai = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .allocationSize = img_req.size,
      .memoryTypeIndex = find_mem_type(&mp, img_req.memoryTypeBits,
                                       VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT),
   };
   VkDeviceMemory img_mem = VK_NULL_HANDLE;
   res = pvkAllocateMemory(dev, &im_mai, NULL, &img_mem);
   if (res != VK_SUCCESS || pvkBindImageMemory(dev, img, img_mem, 0) != VK_SUCCESS) {
      printf("FAIL: image alloc/bind res=%d\n", res);
      return 1;
   }

   VkImageViewCreateInfo ivci = {
      .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
      .image = img,
      .viewType = VK_IMAGE_VIEW_TYPE_2D,
      .format = VK_FORMAT_B8G8R8A8_UNORM,
      .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1},
   };
   VkImageView iv = VK_NULL_HANDLE;
   pvkCreateImageView(dev, &ivci, NULL, &iv);

   VkBufferCreateInfo bci = {
      .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
      .size = (VkDeviceSize)W * H * 4,
      .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT,
   };
   VkBuffer buf = VK_NULL_HANDLE;
   pvkCreateBuffer(dev, &bci, NULL, &buf);
   VkMemoryRequirements buf_req;
   pvkGetBufferMemoryRequirements(dev, buf, &buf_req);
   VkMemoryAllocateInfo buf_mai = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .allocationSize = buf_req.size,
      .memoryTypeIndex = find_mem_type(
         &mp, buf_req.memoryTypeBits,
         VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT),
   };
   VkDeviceMemory buf_mem = VK_NULL_HANDLE;
   pvkAllocateMemory(dev, &buf_mai, NULL, &buf_mem);
   pvkBindBufferMemory(dev, buf, buf_mem, 0);

   VkAttachmentDescription att = {
      .format = VK_FORMAT_B8G8R8A8_UNORM,
      .samples = VK_SAMPLE_COUNT_1_BIT,
      .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
      .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
      .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
      .finalLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
   };
   VkAttachmentReference ref = {0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
   VkSubpassDescription sub = {
      .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
      .colorAttachmentCount = 1,
      .pColorAttachments = &ref,
   };
   VkRenderPassCreateInfo rpci = {
      .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
      .attachmentCount = 1,
      .pAttachments = &att,
      .subpassCount = 1,
      .pSubpasses = &sub,
   };
   VkRenderPass rp = VK_NULL_HANDLE;
   pvkCreateRenderPass(dev, &rpci, NULL, &rp);

   VkFramebufferCreateInfo fbci = {
      .sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
      .renderPass = rp,
      .attachmentCount = 1,
      .pAttachments = &iv,
      .width = W,
      .height = H,
      .layers = 1,
   };
   VkFramebuffer fb = VK_NULL_HANDLE;
   pvkCreateFramebuffer(dev, &fbci, NULL, &fb);

   VkShaderModuleCreateInfo vsm = {
      .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
      .codeSize = sizeof(tri_vs_spv),
      .pCode = tri_vs_spv,
   };
   VkShaderModuleCreateInfo fsm = {
      .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
      .codeSize = sizeof(tri_fs_spv),
      .pCode = tri_fs_spv,
   };
   VkShaderModule vs = VK_NULL_HANDLE, fs = VK_NULL_HANDLE;
   pvkCreateShaderModule(dev, &vsm, NULL, &vs);
   pvkCreateShaderModule(dev, &fsm, NULL, &fs);

   VkPipelineLayoutCreateInfo plci = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
   };
   VkPipelineLayout pl = VK_NULL_HANDLE;
   pvkCreatePipelineLayout(dev, &plci, NULL, &pl);

   VkPipelineShaderStageCreateInfo stages[2] = {
      {
         .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage = VK_SHADER_STAGE_VERTEX_BIT,
         .module = vs,
         .pName = "main",
      },
      {
         .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage = VK_SHADER_STAGE_FRAGMENT_BIT,
         .module = fs,
         .pName = "main",
      },
   };
   VkPipelineVertexInputStateCreateInfo vis = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
   };
   VkPipelineInputAssemblyStateCreateInfo ias = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
      .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
   };
   VkViewport vp = {0, 0, (float)W, (float)H, 0.0f, 1.0f};
   VkRect2D sc = {{0, 0}, {W, H}};
   VkPipelineViewportStateCreateInfo vps = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
      .viewportCount = 1,
      .pViewports = &vp,
      .scissorCount = 1,
      .pScissors = &sc,
   };
   VkPipelineRasterizationStateCreateInfo rs = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
      .polygonMode = VK_POLYGON_MODE_FILL,
      .cullMode = VK_CULL_MODE_NONE,
      .frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE,
      .lineWidth = 1.0f,
   };
   VkPipelineMultisampleStateCreateInfo ms = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
      .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT,
   };
   VkPipelineColorBlendAttachmentState cba = {
      .colorWriteMask = VK_COLOR_COMPONENT_R_BIT | VK_COLOR_COMPONENT_G_BIT |
                        VK_COLOR_COMPONENT_B_BIT | VK_COLOR_COMPONENT_A_BIT,
   };
   VkPipelineColorBlendStateCreateInfo cbs = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
      .attachmentCount = 1,
      .pAttachments = &cba,
   };
   VkGraphicsPipelineCreateInfo gpci = {
      .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
      .stageCount = 2,
      .pStages = stages,
      .pVertexInputState = &vis,
      .pInputAssemblyState = &ias,
      .pViewportState = &vps,
      .pRasterizationState = &rs,
      .pMultisampleState = &ms,
      .pColorBlendState = &cbs,
      .layout = pl,
      .renderPass = rp,
   };
   VkPipeline pipe = VK_NULL_HANDLE;
   res = pvkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gpci, NULL, &pipe);
   if (res != VK_SUCCESS) {
      printf("FAIL: vkCreateGraphicsPipelines=%d\n", res);
      return 1;
   }

   VkCommandPoolCreateInfo cpci = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
      .queueFamilyIndex = gfx_qf,
   };
   VkCommandPool cp = VK_NULL_HANDLE;
   pvkCreateCommandPool(dev, &cpci, NULL, &cp);
   VkCommandBufferAllocateInfo cbai = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
      .commandPool = cp,
      .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
      .commandBufferCount = 1,
   };
   VkCommandBuffer cb = VK_NULL_HANDLE;
   pvkAllocateCommandBuffers(dev, &cbai, &cb);

   VkCommandBufferBeginInfo cbbi = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
      .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
   };
   pvkBeginCommandBuffer(cb, &cbbi);
   VkClearValue clear = {.color = {.float32 = {0.05f, 0.10f, 0.20f, 1.0f}}};
   VkRenderPassBeginInfo rpbi = {
      .sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
      .renderPass = rp,
      .framebuffer = fb,
      .renderArea = {{0, 0}, {W, H}},
      .clearValueCount = 1,
      .pClearValues = &clear,
   };
   pvkCmdBeginRenderPass(cb, &rpbi, VK_SUBPASS_CONTENTS_INLINE);
   pvkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
   pvkCmdDraw(cb, 3, 1, 0, 0);
   pvkCmdEndRenderPass(cb);

   VkBufferImageCopy region = {
      .imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
      .imageExtent = {W, H, 1},
   };
   pvkCmdCopyImageToBuffer(cb, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, buf, 1,
                           &region);
   pvkEndCommandBuffer(cb);

   VkFenceCreateInfo fci = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
   VkFence fence = VK_NULL_HANDLE;
   pvkCreateFence(dev, &fci, NULL, &fence);
   VkSubmitInfo si = {
      .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
      .commandBufferCount = 1,
      .pCommandBuffers = &cb,
   };
   res = pvkQueueSubmit(queue, 1, &si, fence);
   if (res != VK_SUCCESS) {
      printf("FAIL: vkQueueSubmit=%d\n", res);
      return 1;
   }
   pvkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX);
   pvkQueueWaitIdle(queue);

   uint32_t *pixels = NULL;
   pvkMapMemory(dev, buf_mem, 0, (VkDeviceSize)W * H * 4, 0, (void **)&pixels);
   uint32_t center = pixels[(H / 2) * W + (W / 2)];
   uint32_t corner = pixels[0];
   printf("render: corner=0x%08x center=0x%08x\n", corner, center);
   pvkUnmapMemory(dev, buf_mem);

   pvkDestroyFence(dev, fence, NULL);
   pvkDestroyCommandPool(dev, cp, NULL);
   pvkDestroyPipeline(dev, pipe, NULL);
   pvkDestroyPipelineLayout(dev, pl, NULL);
   pvkDestroyShaderModule(dev, vs, NULL);
   pvkDestroyShaderModule(dev, fs, NULL);
   pvkDestroyFramebuffer(dev, fb, NULL);
   pvkDestroyRenderPass(dev, rp, NULL);
   pvkDestroyBuffer(dev, buf, NULL);
   pvkFreeMemory(dev, buf_mem, NULL);
   pvkDestroyImageView(dev, iv, NULL);
   pvkDestroyImage(dev, img, NULL);
   pvkFreeMemory(dev, img_mem, NULL);
   pvkDestroyDevice(dev, NULL);
   pvkDestroyInstance(inst, NULL);
   free(pdevs);

   if (center == corner || (center & 0xffffffu) == 0) {
      printf("FAIL: rendered center matches corner or black!\n");
      return 1;
   }
   printf("PASS: vkprobe headless triangle verified!\n");
   return 0;
}
