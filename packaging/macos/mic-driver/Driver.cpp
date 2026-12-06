// monkvm Mikrofon: a virtual microphone for macOS (AudioServerPlugIn).
//
// The monkvm agent receives the Windows headset microphone over the
// network, decrypts it and forwards raw PCM (48 kHz, mono, signed 16-bit,
// little endian) to 127.0.0.1:24815 over UDP.  This driver listens there
// while an app records from it and plays the samples as microphone input.
//
// Built on libASPL (MIT).  Nothing runs unless an app is recording.

#include <aspl/Driver.hpp>

#include <CoreAudio/AudioServerPlugIn.h>

#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

#include <atomic>
#include <deque>
#include <mutex>
#include <thread>

namespace {

constexpr const char* ListenAddr = "127.0.0.1";
constexpr unsigned short ListenPort = 24815;
constexpr UInt32 SampleRate = 48000;
constexpr UInt32 ChannelCount = 1;
constexpr size_t TargetFrames = SampleRate * 30 / 1000; // start after 30 ms
constexpr size_t MaxFrames = SampleRate * 200 / 1000;   // drop above 200 ms

class MicHandler : public aspl::ControlRequestHandler, public aspl::IORequestHandler
{
public:
    ~MicHandler() override
    {
        Stop();
    }

    OSStatus OnStartIO() override
    {
        Start();
        return kAudioHardwareNoError;
    }

    void OnStopIO() override
    {
        Stop();
    }

    void OnReadClientInput(const std::shared_ptr<aspl::Client>&,
        const std::shared_ptr<aspl::Stream>&,
        Float64,
        Float64,
        void* bytes,
        UInt32 bytesCount) override
    {
        SInt16* out = static_cast<SInt16*>(bytes);
        const UInt32 n = bytesCount / sizeof(SInt16);
        std::lock_guard<std::mutex> lock(mutex_);
        if (!primed_ && queue_.size() >= TargetFrames) {
            primed_ = true;
        }
        for (UInt32 i = 0; i < n; i++) {
            if (primed_ && !queue_.empty()) {
                out[i] = queue_.front();
                queue_.pop_front();
            } else {
                out[i] = 0;
                if (primed_) {
                    primed_ = false; // underrun: re-prime
                }
            }
        }
    }

private:
    void Start()
    {
        if (running_) {
            return;
        }
        int s = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
        if (s < 0) {
            return;
        }
        int yes = 1;
        setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof(yes));
        timeval tv{0, 200000};
        setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
        sockaddr_in addr{};
        addr.sin_family = AF_INET;
        addr.sin_port = htons(ListenPort);
        inet_pton(AF_INET, ListenAddr, &addr.sin_addr);
        if (bind(s, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) != 0) {
            close(s);
            return;
        }
        socket_ = s;
        running_ = true;
        thread_ = std::thread([this] { Receive(); });
    }

    void Stop()
    {
        if (!running_) {
            return;
        }
        running_ = false;
        if (thread_.joinable()) {
            thread_.join();
        }
        close(socket_);
        socket_ = -1;
        std::lock_guard<std::mutex> lock(mutex_);
        queue_.clear();
        primed_ = false;
    }

    void Receive()
    {
        SInt16 buf[4096];
        while (running_) {
            ssize_t r = recv(socket_, buf, sizeof(buf), 0);
            if (r <= 0) {
                continue;
            }
            std::lock_guard<std::mutex> lock(mutex_);
            queue_.insert(queue_.end(), buf, buf + r / sizeof(SInt16));
            if (queue_.size() > MaxFrames) {
                queue_.erase(queue_.begin(), queue_.begin() + (queue_.size() - TargetFrames));
            }
        }
    }

    std::atomic<bool> running_{false};
    int socket_ = -1;
    std::thread thread_;
    std::mutex mutex_;
    std::deque<SInt16> queue_;
    bool primed_ = false;
};

std::shared_ptr<aspl::Driver> CreateDriver()
{
    auto context = std::make_shared<aspl::Context>();

    aspl::DeviceParameters params;
    params.Name = "monkvm Mikrofon";
    params.Manufacturer = "monkvm";
    params.DeviceUID = "com.monkvm.mic.device";
    params.ModelUID = "com.monkvm.mic.model";
    params.SampleRate = SampleRate;
    params.ChannelCount = ChannelCount;

    auto device = std::make_shared<aspl::Device>(context, params);
    device->AddStreamWithControlsAsync(aspl::Direction::Input);

    auto handler = std::make_shared<MicHandler>();
    device->SetControlHandler(handler);
    device->SetIOHandler(handler);

    auto plugin = std::make_shared<aspl::Plugin>(context);
    plugin->AddDevice(device);

    return std::make_shared<aspl::Driver>(context, plugin);
}

} // namespace

extern "C" void* MonkvmMicEntryPoint(CFAllocatorRef, CFUUIDRef typeUUID)
{
    if (!CFEqual(typeUUID, kAudioServerPlugInTypeUUID)) {
        return nullptr;
    }
    static std::shared_ptr<aspl::Driver> driver = CreateDriver();
    return driver->GetReference();
}
