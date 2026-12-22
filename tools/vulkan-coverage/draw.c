// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
// Usage: draw nearest|linear|edge|manual|invariant|mixed > pixels.bin
// compare.py builds the shaders in the working directory and checks both planes.
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <vulkan/vulkan.h>

enum { SIDE = 64, PLANE = SIDE * SIDE * 4, MAX_SHADER = 65536, STRIPS = 9 };
static const VkFormat colour_format = VK_FORMAT_B8G8R8A8_UNORM;
static const VkFormat depth_format = VK_FORMAT_D32_SFLOAT;
static const VkFormat mask_format = VK_FORMAT_R8G8B8A8_UNORM;
static const VkRect2D area = {{0, 0}, {SIDE, SIDE}};
static VkPhysicalDeviceMemoryProperties heaps;
static VkDevice device;

static void fail(const char *reason)
{
    fprintf(stderr, "%s\n", reason);
    exit(1);
}

static void check(VkResult result, const char *call)
{
    if (result != VK_SUCCESS) {
        fprintf(stderr, "%s failed (%d)\n", call, result);
        exit(1);
    }
}
#define VK(call) check((call), #call)

static unsigned open_device(VkInstance instance, bool report)
{
    uint32_t count = 1;
    VkPhysicalDevice gpu;
    VkResult status = vkEnumeratePhysicalDevices(instance, &count, &gpu);
    if (status == VK_INCOMPLETE)
        fail("Multiple Vulkan devices. Select one driver with --icd.");
    check(status, "vkEnumeratePhysicalDevices");
    if (!count)
        fail("No Vulkan device");

    VkPhysicalDeviceProperties props;
    vkGetPhysicalDeviceProperties(gpu, &props);
    if (report)
        fprintf(stderr, "%s (driver %u, subtexel bits %u)\n", props.deviceName,
                props.driverVersion, props.limits.subTexelPrecisionBits);
    if (props.apiVersion < VK_API_VERSION_1_3)
        fail("Vulkan 1.3 needed");
    vkGetPhysicalDeviceMemoryProperties(gpu, &heaps);
    vkGetPhysicalDeviceQueueFamilyProperties(gpu, &count, NULL);
    VkQueueFamilyProperties *families = calloc(count, sizeof(*families));
    if (!families)
        fail("Cannot allocate queue family list");
    vkGetPhysicalDeviceQueueFamilyProperties(gpu, &count, families);
    unsigned family = 0;
    while (family < count && !(families[family].queueFlags & VK_QUEUE_GRAPHICS_BIT))
        family++;
    free(families);
    if (family == count)
        fail("No graphics queue");

    float priority = 1.0f;
    VkDeviceQueueCreateInfo queue = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority,
    };
    VkPhysicalDeviceVulkan13Features features = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES,
        .dynamicRendering = VK_TRUE, .synchronization2 = VK_TRUE,
    };
    VkDeviceCreateInfo info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .pNext = &features, .queueCreateInfoCount = 1, .pQueueCreateInfos = &queue,
    };
    VK(vkCreateDevice(gpu, &info, NULL, &device));
    return family;
}

static VkDeviceMemory allocate(VkMemoryRequirements req, VkMemoryPropertyFlags flags)
{
    for (unsigned i = 0; i < heaps.memoryTypeCount; ++i) {
        if (!(req.memoryTypeBits & (1u << i)) || (heaps.memoryTypes[i].propertyFlags & flags) != flags)
            continue;
        VkMemoryAllocateInfo info = {
            .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            .allocationSize = req.size, .memoryTypeIndex = i,
        };
        VkDeviceMemory memory;
        VK(vkAllocateMemory(device, &info, NULL, &memory));
        return memory;
    }
    fail("No compatible Vulkan memory type");
    return VK_NULL_HANDLE;
}

struct image {
    VkImage handle;
    VkDeviceMemory memory;
    VkImageView view;
    VkImageAspectFlags aspect;
    VkImageLayout layout;
};

static struct image image(VkFormat format, VkImageUsageFlags usage)
{
    struct image img = {.aspect = format == depth_format ? VK_IMAGE_ASPECT_DEPTH_BIT : VK_IMAGE_ASPECT_COLOR_BIT};
    VkImageCreateInfo info = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        .imageType = VK_IMAGE_TYPE_2D, .format = format, .extent = {SIDE, SIDE, 1},
        .mipLevels = 1, .arrayLayers = 1, .samples = VK_SAMPLE_COUNT_1_BIT,
        .tiling = VK_IMAGE_TILING_OPTIMAL, .usage = usage,
    };
    VK(vkCreateImage(device, &info, NULL, &img.handle));
    VkMemoryRequirements req;
    vkGetImageMemoryRequirements(device, img.handle, &req);
    img.memory = allocate(req, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    VK(vkBindImageMemory(device, img.handle, img.memory, 0));
    VkImageViewCreateInfo view = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        .image = img.handle, .viewType = VK_IMAGE_VIEW_TYPE_2D, .format = format,
        .subresourceRange = {img.aspect, 0, 1, 0, 1},
    };
    VK(vkCreateImageView(device, &view, NULL, &img.view));
    return img;
}

static void release(struct image img)
{
    vkDestroyImageView(device, img.view, NULL);
    vkDestroyImage(device, img.handle, NULL);
    vkFreeMemory(device, img.memory, NULL);
}

static void transition(VkCommandBuffer cmd, struct image *img, VkImageLayout next)
{
    VkImageMemoryBarrier2 barrier = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
        .srcStageMask = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        .srcAccessMask = VK_ACCESS_2_MEMORY_WRITE_BIT,
        .dstStageMask = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        .dstAccessMask = VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
        .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED, .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
        .oldLayout = img->layout, .newLayout = next, .image = img->handle,
        .subresourceRange = {img->aspect, 0, 1, 0, 1},
    };
    VkDependencyInfo dependency = {
        .sType = VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        .imageMemoryBarrierCount = 1, .pImageMemoryBarriers = &barrier,
    };
    vkCmdPipelineBarrier2(cmd, &dependency);
    img->layout = next;
}

static VkShaderModule shader(const char *name)
{
    uint32_t words[MAX_SHADER / sizeof(uint32_t)];
    FILE *source = fopen(name, "rb");
    if (!source)
        fail(name);
    size_t bytes = fread(words, 1, sizeof(words), source);
    if (!bytes || bytes % sizeof(uint32_t) || fgetc(source) != EOF || ferror(source))
        fail("Invalid or oversized shader");
    fclose(source);
    VkShaderModuleCreateInfo info = {
        .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize = bytes, .pCode = words,
    };
    VkShaderModule module;
    VK(vkCreateShaderModule(device, &info, NULL, &module));
    return module;
}

enum pass { SINGLE, DEPTH, COLOUR };

static VkPipeline pipeline(VkPipelineLayout layout, enum pass pass, const char *vs, const char *fs)
{
    VkPipelineShaderStageCreateInfo stages[] = {
        {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = shader(vs), .pName = "main"},
        {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = shader(fs), .pName = "main"},
    };
    VkPipelineVertexInputStateCreateInfo inputs = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
    };
    VkPipelineInputAssemblyStateCreateInfo assembly = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
        .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
    };
    VkViewport viewport = {0, 0, SIDE, SIDE, 0, 1};
    VkPipelineViewportStateCreateInfo view = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
        .viewportCount = 1, .pViewports = &viewport, .scissorCount = 1, .pScissors = &area,
    };
    VkPipelineRasterizationStateCreateInfo raster = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
        .lineWidth = 1.0f, .polygonMode = VK_POLYGON_MODE_FILL,
    };
    VkPipelineMultisampleStateCreateInfo samples = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
        .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT,
    };
    VkPipelineDepthStencilStateCreateInfo depth = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO,
        .depthTestEnable = VK_TRUE, .depthWriteEnable = pass != COLOUR,
        .depthCompareOp = pass == COLOUR ? VK_COMPARE_OP_EQUAL : VK_COMPARE_OP_GREATER,
    };
    VkPipelineColorBlendAttachmentState output = {.colorWriteMask = pass == DEPTH ? 0 : 0xf};
    VkPipelineColorBlendStateCreateInfo blend = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
        .attachmentCount = 1, .pAttachments = &output,
    };
    VkPipelineRenderingCreateInfo formats = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO,
        .colorAttachmentCount = 1, .pColorAttachmentFormats = &colour_format,
        .depthAttachmentFormat = depth_format,
    };
    VkGraphicsPipelineCreateInfo info = {
        .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
        .pNext = &formats, .stageCount = 2, .pStages = stages,
        .pVertexInputState = &inputs, .pInputAssemblyState = &assembly, .pViewportState = &view,
        .pRasterizationState = &raster, .pMultisampleState = &samples,
        .pDepthStencilState = &depth, .pColorBlendState = &blend, .layout = layout,
    };
    VkPipeline result;
    VK(vkCreateGraphicsPipelines(device, VK_NULL_HANDLE, 1, &info, NULL, &result));
    vkDestroyShaderModule(device, stages[0].module, NULL);
    vkDestroyShaderModule(device, stages[1].module, NULL);
    return result;
}

static void render(VkCommandBuffer cmd, struct image *colour, struct image *depth,
                   VkPipelineLayout layout, VkDescriptorSet set, VkPipeline first, VkPipeline second)
{
    transition(cmd, colour, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL);
    transition(cmd, depth, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
    VkRenderingAttachmentInfo target = {
        .sType = VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
        .imageView = colour->view, .imageLayout = colour->layout,
        .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR, .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
    };
    VkRenderingAttachmentInfo z = {
        .sType = VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
        .imageView = depth->view, .imageLayout = depth->layout,
        .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR, .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
    };
    VkRenderingInfo rendering = {
        .sType = VK_STRUCTURE_TYPE_RENDERING_INFO,
        .renderArea = area, .layerCount = 1, .colorAttachmentCount = 1,
        .pColorAttachments = &target, .pDepthAttachment = &z,
    };
    vkCmdBeginRendering(cmd, &rendering);
    vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set, 0, NULL);
    for (unsigned i = 0; i < (second ? 2u : 1u); ++i) {
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, i ? second : first);
        vkCmdDraw(cmd, 6, STRIPS, 0, 0);
        // Draw the background last so an incorrect depth write on discard leaves a hole.
        vkCmdDraw(cmd, 3, 1, 6, 0);
    }
    vkCmdEndRendering(cmd);
}

static void submit(VkQueue queue, VkCommandBuffer cmd)
{
    VkMemoryBarrier2 copy = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        .srcStageMask = VK_PIPELINE_STAGE_2_COPY_BIT, .srcAccessMask = VK_ACCESS_2_TRANSFER_WRITE_BIT,
        .dstStageMask = VK_PIPELINE_STAGE_2_HOST_BIT, .dstAccessMask = VK_ACCESS_2_HOST_READ_BIT,
    };
    VkDependencyInfo barrier = {
        .sType = VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        .memoryBarrierCount = 1, .pMemoryBarriers = &copy,
    };
    vkCmdPipelineBarrier2(cmd, &barrier);
    VK(vkEndCommandBuffer(cmd));
    VkFenceCreateInfo info = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VkFence fence;
    VK(vkCreateFence(device, &info, NULL, &fence));
    VkSubmitInfo work = {
        .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
        .commandBufferCount = 1, .pCommandBuffers = &cmd,
    };
    VK(vkQueueSubmit(queue, 1, &work, fence));
    const uint64_t timeout_ns = 5000000000ull;
    VK(vkWaitForFences(device, 1, &fence, VK_TRUE, timeout_ns));
    vkDestroyFence(device, fence, NULL);
}

int main(int argc, char **argv)
{
    if (argc != 2)
        fail("Expected one draw mode");
    const char *mode = argv[1];
    bool invariant = !strcmp(mode, "invariant");
    bool prepass = invariant || !strcmp(mode, "mixed");
    bool nearest = !strcmp(mode, "nearest");
    const char *fs = "mask.spv";
    if (!strcmp(mode, "edge"))
        fs = "edge.spv";
    else if (!strcmp(mode, "manual"))
        fs = "manual.spv";
    else if (!nearest && !prepass && strcmp(mode, "linear"))
        fail("Unknown draw mode");

    VkApplicationInfo app = {
        .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = "vulkan-coverage", .apiVersion = VK_API_VERSION_1_3,
    };
    VkInstanceCreateInfo instance_info = {
        .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app,
    };
    VkInstance instance;
    VK(vkCreateInstance(&instance_info, NULL, &instance));
    unsigned family = open_device(instance, nearest);
    VkQueue queue;
    vkGetDeviceQueue(device, family, 0, &queue);

    struct image mask = image(mask_format, VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_SAMPLED_BIT);
    struct image colour = image(colour_format, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT);
    struct image depth = image(depth_format, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT);

    // Non-overlapping upload, colour and depth planes in one coherent buffer.
    VkBufferCreateInfo buffer_info = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = 3 * PLANE,
        .usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
    };
    VkBuffer buffer;
    VK(vkCreateBuffer(device, &buffer_info, NULL, &buffer));
    VkMemoryRequirements req;
    vkGetBufferMemoryRequirements(device, buffer, &req);
    VkDeviceMemory memory = allocate(req, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    VK(vkBindBufferMemory(device, buffer, memory, 0));
    void *mapping;
    VK(vkMapMemory(device, memory, 0, VK_WHOLE_SIZE, 0, &mapping));
    uint8_t *pixels = mapping;
    memset(pixels, 0, 3 * PLANE);
    for (unsigned y = 0; y < SIDE; ++y) {
        for (unsigned x = 0; x < SIDE; ++x) {
            unsigned phase = (x - y / 8) & 7;
            pixels[4 * (y * SIDE + x) + 3] = phase == 1 || (phase == 2 && (y & 4)) ? 255 : 0;
        }
    }

    VkFilter filter = nearest ? VK_FILTER_NEAREST : VK_FILTER_LINEAR;
    VkSamplerCreateInfo sampler_info = {
        .sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
        .minFilter = filter, .magFilter = filter,
        .addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
    };
    VkSampler sampler;
    VK(vkCreateSampler(device, &sampler_info, NULL, &sampler));
    VkDescriptorSetLayoutBinding binding = {
        .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
        .descriptorCount = 1, .stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT,
    };
    VkDescriptorSetLayoutCreateInfo bindings = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount = 1, .pBindings = &binding,
    };
    VkDescriptorSetLayout set_layout;
    VK(vkCreateDescriptorSetLayout(device, &bindings, NULL, &set_layout));
    VkDescriptorPoolSize size = {binding.descriptorType, 1};
    VkDescriptorPoolCreateInfo pool_info = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets = 1, .poolSizeCount = 1, .pPoolSizes = &size,
    };
    VkDescriptorPool descriptors;
    VK(vkCreateDescriptorPool(device, &pool_info, NULL, &descriptors));
    VkDescriptorSetAllocateInfo alloc = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool = descriptors, .descriptorSetCount = 1, .pSetLayouts = &set_layout,
    };
    VkDescriptorSet set;
    VK(vkAllocateDescriptorSets(device, &alloc, &set));
    VkDescriptorImageInfo texture = {sampler, mask.view, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkWriteDescriptorSet write = {
        .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        .dstSet = set, .descriptorCount = 1, .descriptorType = binding.descriptorType,
        .pImageInfo = &texture,
    };
    vkUpdateDescriptorSets(device, 1, &write, 0, NULL);
    VkPipelineLayoutCreateInfo layout_info = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount = 1, .pSetLayouts = &set_layout,
    };
    VkPipelineLayout layout;
    VK(vkCreatePipelineLayout(device, &layout_info, NULL, &layout));
    VkPipeline first = pipeline(layout, prepass ? DEPTH : SINGLE, prepass ? "invariant.spv" : "strips.spv", fs);
    VkPipeline second = prepass ? pipeline(layout, COLOUR, invariant ? "invariant.spv" : "mixed.spv", fs) : VK_NULL_HANDLE;

    VkCommandPoolCreateInfo commands = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .queueFamilyIndex = family,
    };
    VkCommandPool pool;
    VK(vkCreateCommandPool(device, &commands, NULL, &pool));
    VkCommandBufferAllocateInfo cmd_info = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool = pool, .commandBufferCount = 1, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
    };
    VkCommandBuffer cmd;
    VK(vkAllocateCommandBuffers(device, &cmd_info, &cmd));
    VkCommandBufferBeginInfo begin = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    VK(vkBeginCommandBuffer(cmd, &begin));
    VkBufferImageCopy copy = {
        .imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
        .imageExtent = {SIDE, SIDE, 1},
    };
    transition(cmd, &mask, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
    vkCmdCopyBufferToImage(cmd, buffer, mask.handle, mask.layout, 1, &copy);
    transition(cmd, &mask, texture.imageLayout);
    render(cmd, &colour, &depth, layout, set, first, second);
    transition(cmd, &colour, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    copy.bufferOffset = PLANE;
    vkCmdCopyImageToBuffer(cmd, colour.handle, colour.layout, buffer, 1, &copy);
    transition(cmd, &depth, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    copy.bufferOffset = 2 * PLANE;
    copy.imageSubresource.aspectMask = VK_IMAGE_ASPECT_DEPTH_BIT;
    vkCmdCopyImageToBuffer(cmd, depth.handle, depth.layout, buffer, 1, &copy);
    submit(queue, cmd);
    bool saved = fwrite(pixels + PLANE, PLANE, 2, stdout) == 2 && !fflush(stdout);

    vkDestroyCommandPool(device, pool, NULL);
    vkDestroyPipeline(device, second, NULL);
    vkDestroyPipeline(device, first, NULL);
    vkDestroyPipelineLayout(device, layout, NULL);
    vkDestroyDescriptorPool(device, descriptors, NULL);
    vkDestroyDescriptorSetLayout(device, set_layout, NULL);
    vkDestroySampler(device, sampler, NULL);
    vkUnmapMemory(device, memory);
    vkDestroyBuffer(device, buffer, NULL);
    vkFreeMemory(device, memory, NULL);
    release(depth);
    release(colour);
    release(mask);
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    return saved ? 0 : 1;
}
